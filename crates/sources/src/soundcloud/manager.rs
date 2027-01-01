use std::collections::HashMap;
use std::sync::Mutex;

use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use reqwest::Url;
use serde::Deserialize;
use serde_json::Value;
use songbird::input::Input;

use super::model::{self, SOURCE};
use super::router::{self, RouteKind};
use crate::common::{
    clean_opt, encode_uri_component, load_error, now_ms, parse_tracks, playlist_with_meta,
};
use crate::config::SourcesConfig;
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const API_V2: &str = "https://api-v2.soundcloud.com";
const WEB_HOME: &str = "https://soundcloud.com";
const USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/76.0.3809.100 Safari/537.36";
const CLIENT_ID_TTL_MS: u64 = 3600 * 1000;

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct SoundCloudOptions {
    client_id: Option<String>,
    allow_search: bool,
    filter_out_preview_tracks: bool,
}

impl Default for SoundCloudOptions {
    fn default() -> Self {
        Self { client_id: None, allow_search: true, filter_out_preview_tracks: false }
    }
}

#[derive(Clone)]
struct CachedClientId {
    value: String,
    expires_at_ms: u64,
}

pub struct SoundCloudSource {
    client: crate::outbound::MediaClient,
    no_redirect: crate::outbound::MediaClient,
    static_client_id: Option<String>,
    allow_search: bool,
    filter_previews: bool,
    client_id: Mutex<Option<CachedClientId>>,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<SoundCloudSource> {
    let (_common, opts) = cfg.provider::<SoundCloudOptions>(SOURCE)?;
    let static_client_id = clean_opt(opts.client_id);
    let no_redirect = ctx.no_redirect.clone();

    tracing::info!(allow_search = opts.allow_search, "soundcloud source ready");
    Some(SoundCloudSource {
        client: ctx.http().clone(),
        no_redirect,
        static_client_id,
        allow_search: opts.allow_search,
        filter_previews: opts.filter_out_preview_tracks,
        client_id: Mutex::new(None),
    })
}

impl SoundCloudSource {
    async fn client_id(&self, force: bool) -> Result<String, String> {
        if let Some(id) = &self.static_client_id {
            return Ok(id.clone());
        }
        if !force {
            let guard = self.client_id.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.as_ref()
                && now_ms() < cached.expires_at_ms
            {
                return Ok(cached.value.clone());
            }
        }
        let html = self
            .client
            .get(WEB_HOME)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| format!("SoundCloud home request failed: {e}"))?
            .text()
            .await
            .map_err(|e| format!("SoundCloud home read failed: {}", e.without_url()))?;

        let script_url = model::page_script_regex()
            .find_iter(&html)
            .take(9)
            .last()
            .map(|m| m.as_str().to_owned())
            .ok_or_else(|| String::from("SoundCloud app script URL not found"))?;

        let script = self
            .client
            .get(&script_url)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| format!("SoundCloud script fetch failed: {e}"))?
            .text()
            .await
            .map_err(|e| format!("SoundCloud script read failed: {}", e.without_url()))?;

        let id = model::client_id_regex()
            .captures(&script)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_owned())
            .ok_or_else(|| String::from("SoundCloud client_id not found in script"))?;

        *self.client_id.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(CachedClientId { value: id.clone(), expires_at_ms: now_ms() + CLIENT_ID_TTL_MS });
        Ok(id)
    }

    async fn get_json(&self, url_str: &str) -> Result<Option<Value>, String> {
        for retry in [false, true] {
            let cid = self.client_id(retry).await?;
            let mut url =
                Url::parse(url_str).map_err(|e| format!("invalid SoundCloud URL: {e}"))?;
            url.query_pairs_mut().append_pair("client_id", &cid);
            let res = self
                .client
                .get(url)
                .header("User-Agent", USER_AGENT)
                .send()
                .await
                .map_err(|e| format!("SoundCloud request failed: {e}"))?;
            let status = res.status().as_u16();
            if status == 401 && !retry && self.static_client_id.is_none() {
                continue;
            }
            if status == 404 {
                return Ok(None);
            }
            if !res.status().is_success() {
                return Err(format!("SoundCloud API returned HTTP {status}"));
            }
            let val: Value = res
                .json()
                .await
                .map_err(|e| format!("invalid SoundCloud JSON: {}", e.without_url()))?;
            return Ok(Some(val));
        }
        Err(String::from("SoundCloud authentication failed"))
    }

    async fn search(
        &self,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<LoadOutcome, String> {
        let url = format!(
            "{API_V2}/search/tracks?q={}&offset={offset}&limit={limit}",
            encode_uri_component(query)
        );
        let Some(data) = self.get_json(&url).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks =
            parse_tracks(data.get("collection"), |t| model::parse_track(t, self.filter_previews));
        Ok(if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) })
    }

    async fn resolve_url(&self, web_url: &str) -> Result<LoadOutcome, String> {
        let Some(data) = self
            .get_json(&format!("{API_V2}/resolve?url={}", encode_uri_component(web_url)))
            .await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        match data.get("kind").and_then(Value::as_str) {
            Some("track") => Ok(model::parse_track(&data, self.filter_previews)
                .map_or(LoadOutcome::Empty, LoadOutcome::Track)),
            Some("playlist") => self.load_playlist(data).await,
            Some("user") => self.load_user_tracks(&data).await,
            _ => Ok(LoadOutcome::Empty),
        }
    }

    async fn load_playlist(&self, playlist: Value) -> Result<LoadOutcome, String> {
        let raw_tracks =
            playlist.get("tracks").and_then(Value::as_array).cloned().unwrap_or_default();
        let mut by_id: HashMap<u64, Value> = HashMap::new();
        let mut missing_ids: Vec<u64> = Vec::new();
        let mut ordered_ids: Vec<u64> = Vec::with_capacity(raw_tracks.len());

        for item in raw_tracks {
            let Some(id) = item.get("id").and_then(Value::as_u64) else { continue };
            ordered_ids.push(id);
            if item.get("title").is_some() && item.pointer("/media/transcodings").is_some() {
                by_id.insert(id, item);
            } else {
                missing_ids.push(id);
            }
        }
        for chunk in missing_ids.chunks(50) {
            let joined: Vec<String> = chunk.iter().map(u64::to_string).collect();
            if let Some(Value::Array(list)) =
                self.get_json(&format!("{API_V2}/tracks?ids={}", joined.join(","))).await?
            {
                for item in list {
                    if let Some(id) = item.get("id").and_then(Value::as_u64) {
                        by_id.insert(id, item);
                    }
                }
            }
        }

        let tracks: Vec<Track> = ordered_ids
            .iter()
            .filter_map(|id| by_id.get(id))
            .filter_map(|item| model::parse_track(item, self.filter_previews))
            .collect();
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let name = playlist
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("SoundCloud Playlist")
            .to_owned();
        let url = playlist.get("permalink_url").and_then(Value::as_str).unwrap_or("").to_owned();
        let artwork = playlist
            .get("artwork_url")
            .and_then(Value::as_str)
            .map(|s| s.replace("-large.", "-t500x500."));
        let author = playlist.pointer("/user/username").and_then(Value::as_str).map(str::to_owned);
        let total = playlist.get("track_count").and_then(Value::as_u64);
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "playlist", name, tracks, url, artwork, author, total,
        )))
    }

    async fn load_user_tracks(&self, user: &Value) -> Result<LoadOutcome, String> {
        let Some(uid) = user.get("id").and_then(Value::as_u64) else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(data) = self.get_json(&format!("{API_V2}/users/{uid}/tracks?limit=50")).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks =
            parse_tracks(data.get("collection"), |t| model::parse_track(t, self.filter_previews));
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let username = user.get("username").and_then(Value::as_str).unwrap_or("Artist");
        let url = user.get("permalink_url").and_then(Value::as_str).unwrap_or("").to_owned();
        let artwork = user.get("avatar_url").and_then(Value::as_str).map(str::to_owned);
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "artist",
            format!("{username}'s Tracks"),
            tracks,
            url,
            artwork,
            Some(username.to_owned()),
            total,
        )))
    }

    async fn likes(&self, user: &str, url: &str) -> Result<LoadOutcome, String> {
        let html = self
            .client
            .get(url)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| format!("SoundCloud likes page failed: {e}"))?
            .text()
            .await
            .map_err(|e| format!("SoundCloud likes read failed: {}", e.without_url()))?;
        let Some(caps) = model::liked_user_regex().captures(&html) else {
            return Ok(LoadOutcome::Empty);
        };
        let uid = caps.get(1).map(|m| m.as_str()).unwrap_or("");
        let username = caps.get(2).map_or(user, |m| m.as_str());
        let Some(data) = self.get_json(&format!("{API_V2}/users/{uid}/likes?limit=200")).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks: Vec<Track> = data
            .get("collection")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item.get("track"))
                    .filter_map(|t| model::parse_track(t, self.filter_previews))
                    .collect()
            })
            .unwrap_or_default();
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "playlist",
            format!("Liked by {username}"),
            tracks,
            url.to_owned(),
            None,
            Some(username.to_owned()),
            total,
        )))
    }

    async fn resolve_short_link(
        &self,
        url: &str,
        use_head: bool,
    ) -> Result<Option<String>, String> {
        if use_head {
            let res = self
                .no_redirect
                .head(url)
                .header("User-Agent", USER_AGENT)
                .send()
                .await
                .map_err(|e| format!("SoundCloud short link failed: {e}"))?;
            return Ok(res
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .map(router::non_mobile_url));
        }
        let res = self
            .client
            .get(url)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| format!("SoundCloud mobile link failed: {e}"))?;
        Ok(Some(router::non_mobile_url(res.url().as_str())))
    }

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier, self.allow_search) else {
            return LoadOutcome::Empty;
        };
        let res = match route {
            RouteKind::Search { query, offset, limit } => self.search(&query, offset, limit).await,
            RouteKind::ShortLink { url, use_head } => {
                match self.resolve_short_link(&url, use_head).await {
                    Ok(Some(resolved)) => return Box::pin(self.resolve(&resolved)).await,
                    Ok(None) => Ok(LoadOutcome::Empty),
                    Err(e) => Err(e),
                }
            }
            RouteKind::Likes { user, url } => self.likes(&user, &url).await,
            RouteKind::ResolveUrl(url) => self.resolve_url(&url).await,
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

#[async_trait]
impl AudioSource for SoundCloudSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(identifier, self.allow_search)
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        self.resolve(identifier).await
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved SoundCloud track"))?;
        let (is_hls, lookup_url) = if let Some(u) = info.identifier.strip_prefix("O:") {
            (true, u)
        } else if let Some(u) = info.identifier.strip_prefix("U:") {
            (true, u)
        } else if let Some(u) = info.identifier.strip_prefix("M:") {
            (false, u)
        } else {
            return Err(String::from("unsupported SoundCloud track format"));
        };
        let Some(json) = self.get_json(lookup_url).await? else {
            return Err(String::from("SoundCloud playback lookup returned 404"));
        };
        let playback_url = json
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("SoundCloud response missing playback URL"))?;
        Ok(if is_hls { ctx.vod_hls_input(playback_url) } else { ctx.http_input(playback_url) })
    }
}
