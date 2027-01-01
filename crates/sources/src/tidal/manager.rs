use std::sync::Mutex;

use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use serde::Deserialize;
use serde_json::Value;
use songbird::input::Input;

use super::model::{self, SOURCE, USER_AGENT};
use super::router::{self, RouteKind};
use crate::common::{
    clean_opt, encode_uri_component, load_error, now_ms, parse_tracks, playlist_with_meta,
};
use crate::config::{SourceConfigError, SourcesConfig};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const API_BASE: &str = "https://api.tidal.com/v1";
const ASSET_URL: &str = "https://tidal.com/assets/index-CJ0DsMmf.js";
const TOKEN_TTL_MS: u64 = 7 * 24 * 60 * 60 * 1000;
const TOKEN_BUFFER_MS: u64 = 10_000;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct TidalOptions {
    token: Option<String>,
    country_code: Option<String>,
}

#[derive(Clone)]
struct CachedToken {
    value: String,
    expires_at_ms: u64,
}

pub struct TidalSource {
    client: crate::outbound::MediaClient,
    static_token: Option<String>,
    country_code: String,
    playlist_load_limit: usize,
    album_load_limit: usize,
    artist_load_limit: usize,
    mirrors: Vec<String>,
    token: Mutex<Option<CachedToken>>,
}

pub(crate) fn build(
    cfg: &SourcesConfig,
    ctx: &SourceContext,
) -> Result<Option<TidalSource>, SourceConfigError> {
    let Some((common, opts)) = cfg.provider::<TidalOptions>(SOURCE) else {
        return Ok(None);
    };
    let country_code = opts
        .country_code
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("US")
        .to_ascii_uppercase();
    let static_token = clean_opt(opts.token);

    tracing::info!(country = %country_code, "tidal source ready");
    Ok(Some(TidalSource {
        client: ctx.http().clone(),
        static_token,
        country_code,
        playlist_load_limit: common.playlist_load_limit.clamp(1, 100),
        album_load_limit: common.album_load_limit.clamp(1, 100),
        artist_load_limit: common.artist_load_limit.clamp(1, 10),
        mirrors: common.mirrors,
        token: Mutex::new(None),
    }))
}

impl TidalSource {
    async fn token(&self) -> Result<String, String> {
        if let Some(tok) = &self.static_token {
            return Ok(tok.clone());
        }
        {
            let guard = self.token.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(cached) = guard.as_ref()
                && now_ms() + TOKEN_BUFFER_MS < cached.expires_at_ms
            {
                return Ok(cached.value.clone());
            }
        }
        let res = self
            .client
            .get(ASSET_URL)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| format!("Tidal token bundle fetch failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("Tidal token bundle returned HTTP {}", res.status()));
        }
        let script = res
            .text()
            .await
            .map_err(|e| format!("Tidal token bundle read failed: {}", e.without_url()))?;
        let mut caps = model::client_id_regex().captures_iter(&script);
        caps.next();
        let value = caps
            .next()
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_owned())
            .ok_or_else(|| String::from("Tidal token not found in web bundle"))?;
        *self.token.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(CachedToken { value: value.clone(), expires_at_ms: now_ms() + TOKEN_TTL_MS });
        Ok(value)
    }

    async fn get_json(&self, path: &str) -> Result<Option<Value>, String> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let url = format!("{API_BASE}{path}{sep}countryCode={}", self.country_code);
        for attempt in 0..2 {
            let tok = self.token().await?;
            let res = self
                .client
                .get(&url)
                .header("User-Agent", USER_AGENT)
                .header("Accept-Language", "en-US")
                .header("x-tidal-token", &tok)
                .send()
                .await
                .map_err(|e| format!("Tidal API request failed: {e}"))?;
            let status = res.status().as_u16();
            if matches!(status, 401 | 403) && attempt == 0 && self.static_token.is_none() {
                *self.token.lock().unwrap_or_else(|e| e.into_inner()) = None;
                continue;
            }
            if matches!(status, 204 | 404) {
                return Ok(None);
            }
            if !res.status().is_success() {
                return Err(format!("Tidal API returned HTTP {status}"));
            }
            let json = res
                .json::<Value>()
                .await
                .map_err(|e| format!("invalid Tidal JSON: {}", e.without_url()))?;
            return Ok(Some(json));
        }
        Err(String::from("Tidal authentication failed"))
    }

    async fn search(&self, query: &str) -> Result<LoadOutcome, String> {
        let q = encode_uri_component(query);
        let Some(data) = self.get_json(&format!("/search?query={q}&limit=10&types=TRACKS")).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks = parse_tracks(data.pointer("/tracks/items"), model::parse_track);
        Ok(if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) })
    }

    async fn track(&self, id: &str) -> Result<LoadOutcome, String> {
        let Some(data) = self.get_json(&format!("/tracks/{id}")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::parse_track(&data).map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn recommendations(&self, id: &str) -> Result<LoadOutcome, String> {
        let Some(data) = self.get_json(&format!("/tracks/{id}")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(mix_id) =
            data.pointer("/mixes/TRACK_MIX").and_then(Value::as_str).filter(|s| !s.is_empty())
        else {
            return Ok(LoadOutcome::Empty);
        };
        self.mix(mix_id, Some(String::from("Tidal Recommendations"))).await
    }

    async fn mix(&self, id: &str, name_override: Option<String>) -> Result<LoadOutcome, String> {
        let Some(page) = self.get_json(&format!("/mixes/{id}/items?limit=100")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks = parse_tracks(page.get("items"), model::parse_track);
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "recommendations",
            name_override.unwrap_or_else(|| format!("Mix: {id}")),
            tracks,
            format!("https://tidal.com/browse/mix/{id}"),
            None,
            None,
            total,
        )))
    }

    async fn collection(&self, id: &str, is_album: bool) -> Result<LoadOutcome, String> {
        let (kind, limit) = if is_album {
            ("album", self.album_load_limit)
        } else {
            ("playlist", self.playlist_load_limit)
        };
        let Some(info) = self.get_json(&format!("/{kind}s/{id}")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(page) = self.get_json(&format!("/{kind}s/{id}/tracks?limit={limit}")).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks = parse_tracks(page.get("items"), model::parse_track);
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let title = info
            .get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Tidal")
            .to_owned();
        let artwork = model::cover_url(info.get("cover"), "1080x1080")
            .or_else(|| model::cover_url(info.get("squareImage"), "1080x1080"))
            .or_else(|| model::cover_url(info.get("image"), "1080x1080"));
        let author = info
            .pointer("/artist/name")
            .or_else(|| info.pointer("/creator/name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                (info.get("type").and_then(Value::as_str) == Some("EDITORIAL"))
                    .then(|| String::from("TIDAL"))
            });
        let total = info.get("numberOfTracks").and_then(Value::as_u64);
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            kind,
            title,
            tracks,
            format!("https://tidal.com/browse/{kind}/{id}"),
            artwork,
            author,
            total,
        )))
    }

    async fn artist(&self, id: &str) -> Result<LoadOutcome, String> {
        let Some(info) = self.get_json(&format!("/artists/{id}")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(page) = self
            .get_json(&format!("/artists/{id}/toptracks?limit={}", self.artist_load_limit))
            .await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks = parse_tracks(page.get("items"), model::parse_track);
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let name = info
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown Artist")
            .to_owned();
        let artwork = model::cover_url(info.get("picture"), "1280x1280");
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "artist",
            format!("{name}'s Top Tracks"),
            tracks,
            format!("https://tidal.com/browse/artist/{id}"),
            artwork,
            Some(name),
            total,
        )))
    }

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier) else {
            return LoadOutcome::Empty;
        };
        let res = match route {
            RouteKind::Search(q) => self.search(&q).await,
            RouteKind::Recommendations(id) => self.recommendations(&id).await,
            RouteKind::Track(id) => self.track(&id).await,
            RouteKind::Album(id) => self.collection(&id, true).await,
            RouteKind::Playlist(id) => self.collection(&id, false).await,
            RouteKind::Mix(id) => self.mix(&id, None).await,
            RouteKind::Artist(id) => self.artist(&id).await,
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

#[async_trait]
impl AudioSource for TidalSource {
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

    async fn open(&self, _track: &Track, _ctx: &SourceContext) -> Result<Input, String> {
        Err(String::from("tidal tracks require mirror playback via SourceRegistry"))
    }
}
