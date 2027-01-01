use std::collections::{BTreeSet, HashMap};
use std::sync::Mutex;

use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use serde::Deserialize;
use serde_json::Value;
use songbird::input::Input;

use super::model::{self, SOURCE};
use super::router::{self, RouteKind};
use crate::common::{clean_opt, encode_uri_component, load_error, now_ms, playlist_with_meta};
use crate::config::{SourceConfigError, SourcesConfig};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const STOREFRONT_URL: &str = "https://music.apple.com";
const API_BASE: &str = "https://api.music.apple.com/v1/";
const PAGE_LIMIT: usize = 300;
const TOKEN_SKEW_MS: u64 = 5_000;
const DEFAULT_ORIGIN: &str = "https://music.apple.com";

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AppleMusicOptions {
    media_api_token: Option<String>,
    country_code: Option<String>,
}

#[derive(Clone)]
struct CachedToken {
    value: String,
    origin: String,
    expires_at_ms: u64,
}

pub struct AppleMusicSource {
    client: crate::outbound::MediaClient,
    static_token: Option<String>,
    country_code: String,
    playlist_load_limit: usize,
    album_load_limit: usize,
    mirrors: Vec<String>,
    token: Mutex<Option<CachedToken>>,
}

pub(crate) fn build(
    cfg: &SourcesConfig,
    ctx: &SourceContext,
) -> Result<Option<AppleMusicSource>, SourceConfigError> {
    let Some((common, opts)) = cfg.provider::<AppleMusicOptions>(SOURCE) else {
        return Ok(None);
    };
    let country = opts
        .country_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("US")
        .to_ascii_lowercase();
    let static_token = clean_opt(opts.media_api_token);

    tracing::info!(country = %country, "applemusic source ready");
    Ok(Some(AppleMusicSource {
        client: ctx.http().clone(),
        static_token,
        country_code: country,
        playlist_load_limit: common.playlist_load_limit.max(1),
        album_load_limit: common.album_load_limit.max(1),
        mirrors: common.mirrors,
        token: Mutex::new(None),
    }))
}

impl AppleMusicSource {
    async fn token(&self) -> Result<CachedToken, String> {
        if let Some(raw) = &self.static_token {
            let (_, origin) = model::parse_jwt_claims(raw);
            return Ok(CachedToken {
                value: raw.clone(),
                origin: origin
                    .map_or_else(|| String::from(DEFAULT_ORIGIN), |o| format!("https://{o}")),
                expires_at_ms: u64::MAX,
            });
        }
        {
            let guard = self.token.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.as_ref()
                && (cached.expires_at_ms == 0 || now_ms() + TOKEN_SKEW_MS < cached.expires_at_ms)
            {
                return Ok(cached.clone());
            }
        }

        let html = self
            .client
            .get(STOREFRONT_URL)
            .send()
            .await
            .map_err(|e| format!("Apple Music storefront request failed: {e}"))?
            .text()
            .await
            .map_err(|e| format!("Apple Music storefront body error: {}", e.without_url()))?;

        let script_path = model::script_regex()
            .captures(&html)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_owned())
            .ok_or_else(|| String::from("Apple Music script URL not found"))?;
        let script_url = format!("{STOREFRONT_URL}{script_path}");

        let js = self
            .client
            .get(&script_url)
            .send()
            .await
            .map_err(|e| format!("Apple Music bundle fetch failed: {e}"))?
            .text()
            .await
            .map_err(|e| format!("Apple Music bundle read failed: {}", e.without_url()))?;

        let jwt = model::jwt_regex()
            .find(&js)
            .map(|m| m.as_str().to_owned())
            .ok_or_else(|| String::from("Apple Music developer token not found"))?;
        let (exp_ms, origin) = model::parse_jwt_claims(&jwt);
        let cached = CachedToken {
            value: jwt,
            origin: origin.map_or_else(|| String::from(DEFAULT_ORIGIN), |o| format!("https://{o}")),
            expires_at_ms: exp_ms,
        };
        *self.token.lock().unwrap_or_else(|e| e.into_inner()) = Some(cached.clone());
        Ok(cached)
    }

    async fn get_json(&self, path: &str) -> Result<Option<Value>, String> {
        let url = format!("{API_BASE}{path}");
        for attempt in 0..2 {
            let tok = self.token().await?;
            let res = self
                .client
                .get(&url)
                .bearer_auth(&tok.value)
                .header("Origin", &tok.origin)
                .send()
                .await
                .map_err(|e| format!("Apple Music API request failed: {e}"))?;
            let status = res.status().as_u16();
            if status == 401 && attempt == 0 && self.static_token.is_none() {
                *self.token.lock().unwrap_or_else(|e| e.into_inner()) = None;
                continue;
            }
            if status == 404 {
                return Ok(None);
            }
            if !res.status().is_success() {
                return Err(format!("Apple Music API returned HTTP {status}"));
            }
            let json = res
                .json::<Value>()
                .await
                .map_err(|e| format!("invalid Apple Music JSON: {}", e.without_url()))?;
            return Ok(Some(json));
        }
        Err(String::from("Apple Music authentication failed"))
    }

    async fn artist_covers(&self, items: &[Value]) -> HashMap<String, String> {
        let ids: BTreeSet<String> =
            items.iter().filter_map(|item| model::extract_artist_id(Some(item))).collect();
        if ids.is_empty() {
            return HashMap::new();
        }
        let mut covers = HashMap::new();
        let joined: Vec<&str> = ids.iter().map(String::as_str).collect();
        for chunk in joined.chunks(25) {
            let path = format!("catalog/{}/artists?ids={}", self.country_code, chunk.join(","));
            if let Ok(Some(res)) = self.get_json(&path).await
                && let Some(list) = res.get("data").and_then(Value::as_array)
            {
                for artist in list {
                    if let (Some(id), Some(url)) = (
                        artist.get("id").and_then(Value::as_str),
                        model::artwork_url(artist.pointer("/attributes/artwork")),
                    ) {
                        covers.insert(id.to_owned(), url);
                    }
                }
            }
        }
        covers
    }

    async fn search(&self, query: &str, preview: bool) -> Result<LoadOutcome, String> {
        let q = encode_uri_component(query);
        let path =
            format!("catalog/{}/search?term={q}&limit=25&extend=artistUrl", self.country_code);
        let Some(data) = self.get_json(&path).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let items = data
            .pointer("/results/songs/data")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if items.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let covers = self.artist_covers(&items).await;
        let tracks: Vec<Track> =
            items.iter().filter_map(|i| model::parse_track(i, preview, &covers, None)).collect();
        Ok(if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) })
    }

    async fn song(&self, id: &str, country: &str, preview: bool) -> Result<LoadOutcome, String> {
        let path = format!("catalog/{country}/songs/{id}?extend=artistUrl");
        let Some(data) = self.get_json(&path).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(item) = data.pointer("/data/0") else {
            return Ok(LoadOutcome::Empty);
        };
        let covers = self.artist_covers(std::slice::from_ref(item)).await;
        Ok(model::parse_track(item, preview, &covers, None)
            .map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn collection(
        &self,
        id: &str,
        country: &str,
        is_album: bool,
        preview: bool,
    ) -> Result<LoadOutcome, String> {
        let (kind_path, meta_kind, author_key, page_limit) = if is_album {
            ("albums", "album", "artistName", self.album_load_limit)
        } else {
            ("playlists", "playlist", "curatorName", self.playlist_load_limit)
        };
        let Some(meta) =
            self.get_json(&format!("catalog/{country}/{kind_path}/{id}?extend=artistUrl")).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(attrs) = meta.pointer("/data/0/attributes") else {
            return Ok(LoadOutcome::Empty);
        };
        let name = attrs
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Apple Music")
            .to_owned();
        let author = attrs
            .get(author_key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let url = attrs.get("url").and_then(Value::as_str).map_or_else(
            || format!("https://music.apple.com/{country}/{meta_kind}/{id}"),
            str::to_owned,
        );
        let artwork = model::artwork_url(attrs.get("artwork"));
        let total = attrs.get("trackCount").and_then(Value::as_u64);

        let mut items = Vec::new();
        for page_idx in 0..page_limit {
            let offset = page_idx * PAGE_LIMIT;
            let page_path = format!(
                "catalog/{country}/{kind_path}/{id}/tracks?limit={PAGE_LIMIT}&offset={offset}&extend=artistUrl"
            );
            let Some(page) = self.get_json(&page_path).await? else {
                break;
            };
            if let Some(arr) = page.get("data").and_then(Value::as_array) {
                items.extend(arr.iter().cloned());
            }
            if page.get("next").and_then(Value::as_str).is_none() {
                break;
            }
        }
        if items.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let covers = self.artist_covers(&items).await;
        let tracks: Vec<Track> =
            items.iter().filter_map(|i| model::parse_track(i, preview, &covers, None)).collect();
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            meta_kind, name, tracks, url, artwork, author, total,
        )))
    }

    async fn artist(&self, id: &str, country: &str, preview: bool) -> Result<LoadOutcome, String> {
        let Some(top) =
            self.get_json(&format!("catalog/{country}/artists/{id}/view/top-songs")).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(artist) = self.get_json(&format!("catalog/{country}/artists/{id}")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let attrs = artist.pointer("/data/0/attributes");
        let name = attrs
            .and_then(|a| a.get("name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown Artist")
            .to_owned();
        let artwork = model::artwork_url(attrs.and_then(|a| a.get("artwork")));
        let url = attrs.and_then(|a| a.get("url")).and_then(Value::as_str).map_or_else(
            || format!("https://music.apple.com/{country}/artist/{id}"),
            str::to_owned,
        );

        let items = top.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
        let covers = HashMap::new();
        let tracks: Vec<Track> = items
            .iter()
            .filter_map(|i| model::parse_track(i, preview, &covers, artwork.as_deref()))
            .collect();
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "artist",
            format!("{name}'s Top Tracks"),
            tracks,
            url,
            artwork,
            Some(name),
            total,
        )))
    }

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier) else {
            return LoadOutcome::Empty;
        };
        let res = match route.kind {
            RouteKind::Search(q) => self.search(&q, route.preview).await,
            RouteKind::Song { id, country } => {
                self.song(&id, country.as_deref().unwrap_or(&self.country_code), route.preview)
                    .await
            }
            RouteKind::Album { id, country } => {
                self.collection(
                    &id,
                    country.as_deref().unwrap_or(&self.country_code),
                    true,
                    route.preview,
                )
                .await
            }
            RouteKind::Playlist { id, country } => {
                self.collection(
                    &id,
                    country.as_deref().unwrap_or(&self.country_code),
                    false,
                    route.preview,
                )
                .await
            }
            RouteKind::Artist { id, country } => {
                self.artist(&id, country.as_deref().unwrap_or(&self.country_code), route.preview)
                    .await
            }
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

#[async_trait]
impl AudioSource for AppleMusicSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn mirror_providers(&self) -> Option<&[String]> {
        Some(&self.mirrors)
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(identifier)
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        self.resolve(identifier).await
    }

    async fn load_search(
        &self,
        query: &str,
        types: crate::search::SearchTypes,
        _ctx: &SourceContext,
    ) -> Result<Option<crate::search::AudioSearchResult>, String> {
        use crate::search::SearchType;

        let Some(RouteKind::Search(term)) = router::route(query).map(|r| r.kind) else {
            return Ok(None);
        };
        let mut kinds = Vec::new();
        if types.contains(SearchType::Text) {
            kinds.push("terms");
        }
        let mut api_types = Vec::new();
        for (kind, name) in [
            (SearchType::Track, "songs"),
            (SearchType::Album, "albums"),
            (SearchType::Artist, "artists"),
            (SearchType::Playlist, "playlists"),
        ] {
            if types.contains(kind) {
                api_types.push(name);
            }
        }
        if !api_types.is_empty() {
            kinds.push("topResults");
        }
        let mut path = format!(
            "catalog/{}/search/suggestions?term={}&extend=artistUrl&kinds={}",
            self.country_code,
            encode_uri_component(&term),
            kinds.join(",")
        );
        if !api_types.is_empty() {
            path.push_str("&types=");
            path.push_str(&api_types.join(","));
        }
        let Some(data) = self.get_json(&path).await? else {
            return Ok(None);
        };
        Ok(Some(model::parse_search_suggestions(&data, types)))
    }

    async fn open(&self, _track: &Track, _ctx: &SourceContext) -> Result<Input, String> {
        Err(String::from("applemusic tracks require mirror playback via SourceRegistry"))
    }
}
