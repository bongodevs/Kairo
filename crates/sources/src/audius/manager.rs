use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::{Track, UNKNOWN_AUTHOR};
use reqwest::header::LOCATION;
use serde::Deserialize;
use serde_json::Value;
use songbird::input::Input;

use super::model::{self, SOURCE};
use super::router::{self, RouteKind};
use crate::common::{
    clean_opt, encode_uri_component, id_str, load_error, parse_tracks, playlist_with_meta,
};
use crate::config::SourcesConfig;
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const API_BASE: &str = "https://api.audius.co/v1";

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AudiusOptions {
    allow_search: bool,
    app_name: String,
    search_limit: usize,
}

impl Default for AudiusOptions {
    fn default() -> Self {
        Self { allow_search: true, app_name: String::from("kairo"), search_limit: 20 }
    }
}

pub struct AudiusSource {
    client: crate::outbound::MediaClient,
    no_redirect: crate::outbound::MediaClient,
    allow_search: bool,
    app_name: String,
    search_limit: usize,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<AudiusSource> {
    let (_, opts) = cfg.provider::<AudiusOptions>(SOURCE)?;
    let app_name = clean_opt(Some(opts.app_name)).unwrap_or_else(|| String::from("kairo"));
    let no_redirect = ctx.no_redirect.clone();
    tracing::info!(app_name = %app_name, "audius source ready");
    Some(AudiusSource {
        client: ctx.http().clone(),
        no_redirect,
        allow_search: opts.allow_search,
        app_name,
        search_limit: opts.search_limit.clamp(1, 50),
    })
}

impl AudiusSource {
    async fn get_json(&self, path: &str) -> Result<Option<Value>, String> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let url = format!("{API_BASE}{path}{sep}app_name={}", encode_uri_component(&self.app_name));
        let res = self
            .client
            .get(&url)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| format!("Audius API request failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(format!("Audius API returned HTTP {}", res.status()));
        }
        res.json::<Value>()
            .await
            .map(Some)
            .map_err(|e| format!("invalid Audius JSON: {}", e.without_url()))
    }

    async fn search(&self, query: &str) -> Result<LoadOutcome, String> {
        let Some(data) =
            self.get_json(&format!("/tracks/search?query={}", encode_uri_component(query))).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let mut tracks = parse_tracks(data.get("data"), model::parse_track);
        tracks.truncate(self.search_limit);
        Ok(if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) })
    }

    async fn user_tracks(&self, handle: &str) -> Result<LoadOutcome, String> {
        let enc = encode_uri_component(handle);
        let Some(data) = self.get_json(&format!("/users/handle/{enc}/tracks")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks = parse_tracks(data.get("data"), model::parse_track);
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let author = tracks
            .first()
            .and_then(Track::info)
            .map_or_else(|| handle.to_owned(), |i| i.author.clone());
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "artist",
            format!("{author}'s Tracks"),
            tracks,
            format!("https://audius.co/{handle}"),
            None,
            Some(author),
            total,
        )))
    }

    async fn resolve_url(&self, raw_url: &str) -> Result<LoadOutcome, String> {
        let Some(resp) =
            self.get_json(&format!("/resolve?url={}", encode_uri_component(raw_url))).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(data) = resp.get("data") else {
            return Ok(LoadOutcome::Empty);
        };
        let item = match data {
            Value::Array(arr) => match arr.first() {
                Some(first) => first,
                None => return Ok(LoadOutcome::Empty),
            },
            other => other,
        };
        if let Some(track) = model::parse_track(item)
            && item.get("tracks").is_none()
        {
            return Ok(LoadOutcome::Track(track));
        }
        let mut tracks = parse_tracks(item.get("tracks"), model::parse_track);
        if tracks.is_empty()
            && let Some(pid) = id_str(item.get("id"))
            && let Some(pl_tracks) = self.get_json(&format!("/playlists/{pid}/tracks")).await?
        {
            tracks = parse_tracks(pl_tracks.get("data"), model::parse_track);
        }
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let kind = if item.get("is_album").and_then(Value::as_bool) == Some(true) {
            "album"
        } else {
            "playlist"
        };
        let title = item
            .get("playlist_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Audius Playlist")
            .to_owned();
        let author = item
            .pointer("/user/name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(UNKNOWN_AUTHOR)
            .to_owned();
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            kind,
            title,
            tracks,
            raw_url.to_owned(),
            model::best_artwork(item.get("artwork")),
            Some(author),
            total,
        )))
    }

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier, self.allow_search) else {
            return LoadOutcome::Empty;
        };
        let res = match route {
            RouteKind::Search(q) => self.search(&q).await,
            RouteKind::User(handle) => self.user_tracks(&handle).await,
            RouteKind::Resolve(url) => self.resolve_url(&url).await,
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

#[async_trait]
impl AudioSource for AudiusSource {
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
        let info = track.info().ok_or_else(|| String::from("unresolved Audius track"))?;
        let endpoint = format!(
            "{API_BASE}/tracks/{}/stream?app_name={}",
            encode_uri_component(&info.identifier),
            encode_uri_component(&self.app_name)
        );
        if let Ok(res) = self.no_redirect.get(&endpoint).send().await
            && let Some(loc) = res.headers().get(LOCATION).and_then(|v| v.to_str().ok())
        {
            return Ok(ctx.http_input(loc));
        }
        Ok(ctx.http_input(&endpoint))
    }
}
