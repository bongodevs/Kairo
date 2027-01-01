use std::sync::Mutex;

use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use serde::Deserialize;
use serde_json::{Value, json};
use songbird::input::Input;

use super::model::{self, SOURCE};
use super::router::{self, RouteKind};
use crate::common::{
    clean_opt, encode_uri_component, id_str, load_error, now_ms, parse_tracks, playlist_with_meta,
};
use crate::config::SourcesConfig;
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const API_URL: &str = "https://www.qobuz.com/api.json/0.2/";
const PLAY_LOGIN_URL: &str = "https://play.qobuz.com/login";
const PLAY_BASE: &str = "https://play.qobuz.com";

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct QobuzOptions {
    user_token: Option<String>,
    app_id: Option<String>,
    app_secret: Option<String>,
}

#[derive(Clone)]
struct AppCreds {
    app_id: String,
    app_secret: String,
}

pub struct QobuzSource {
    client: crate::outbound::MediaClient,
    user_token: String,
    static_app_id: Option<String>,
    static_app_secret: Option<String>,
    playlist_load_limit: usize,
    album_load_limit: usize,
    artist_load_limit: usize,
    creds: Mutex<Option<AppCreds>>,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<QobuzSource> {
    let (common, opts) = cfg.provider::<QobuzOptions>(SOURCE)?;
    let Some(user_token) = clean_opt(opts.user_token) else {
        tracing::info!("qobuz skipped: missing userToken");
        return None;
    };
    tracing::info!("qobuz source ready");
    Some(QobuzSource {
        client: ctx.http().clone(),
        user_token,
        static_app_id: clean_opt(opts.app_id),
        static_app_secret: clean_opt(opts.app_secret),
        playlist_load_limit: common.playlist_load_limit.clamp(1, 1000),
        album_load_limit: common.album_load_limit.clamp(1, 500),
        artist_load_limit: common.artist_load_limit.clamp(1, 50),
        creds: Mutex::new(None),
    })
}

impl QobuzSource {
    async fn app_creds(&self) -> Result<AppCreds, String> {
        if let (Some(id), Some(secret)) = (&self.static_app_id, &self.static_app_secret) {
            return Ok(AppCreds { app_id: id.clone(), app_secret: secret.clone() });
        }
        {
            let guard = self.creds.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(c) = guard.as_ref() {
                return Ok(c.clone());
            }
        }
        let html = self
            .client
            .get(PLAY_LOGIN_URL)
            .send()
            .await
            .map_err(|e| format!("Qobuz login page failed: {e}"))?
            .text()
            .await
            .map_err(|e| format!("Qobuz login page read failed: {}", e.without_url()))?;
        let bundle_path = model::extract_app_credentials(&html)
            .ok_or_else(|| String::from("Qobuz bundle URL not found"))?;
        let js = self
            .client
            .get(format!("{PLAY_BASE}{bundle_path}"))
            .send()
            .await
            .map_err(|e| format!("Qobuz bundle fetch failed: {e}"))?
            .text()
            .await
            .map_err(|e| format!("Qobuz bundle read failed: {}", e.without_url()))?;
        let (app_id, app_secret) = model::parse_bundle_credentials(&js)?;
        let out = AppCreds {
            app_id: self.static_app_id.clone().unwrap_or(app_id),
            app_secret: self.static_app_secret.clone().unwrap_or(app_secret),
        };
        *self.creds.lock().unwrap_or_else(|e| e.into_inner()) = Some(out.clone());
        Ok(out)
    }

    async fn get_json(&self, path: &str) -> Result<Option<Value>, String> {
        let creds = self.app_creds().await?;
        let res = self
            .client
            .get(format!("{API_URL}{path}"))
            .header("Accept", "application/json")
            .header("x-app-id", &creds.app_id)
            .header("x-user-auth-token", &self.user_token)
            .send()
            .await
            .map_err(|e| format!("Qobuz API failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(format!("Qobuz API returned HTTP {}", res.status()));
        }
        let val = res
            .json::<Value>()
            .await
            .map_err(|e| format!("invalid Qobuz JSON: {}", e.without_url()))?;
        Ok(Some(val))
    }

    async fn search(&self, query: &str) -> Result<LoadOutcome, String> {
        let path =
            format!("catalog/search?query={}&limit=15&type=tracks", encode_uri_component(query));
        let Some(data) = self.get_json(&path).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks = parse_tracks(data.pointer("/tracks/items"), |t| model::parse_track(t, None));
        Ok(if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) })
    }

    async fn isrc(&self, code: &str) -> Result<LoadOutcome, String> {
        let path =
            format!("catalog/search?query={}&limit=15&type=tracks", encode_uri_component(code));
        let Some(data) = self.get_json(&path).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let first = data.pointer("/tracks/items/0").and_then(|t| model::parse_track(t, None));
        Ok(first.map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn track(&self, id: &str) -> Result<LoadOutcome, String> {
        let Some(data) =
            self.get_json(&format!("track/get?track_id={}", encode_uri_component(id))).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::parse_track(&data, None).map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn album(&self, id: &str) -> Result<LoadOutcome, String> {
        let path = format!(
            "album/get?album_id={}&limit={}&offset=0",
            encode_uri_component(id),
            self.album_load_limit
        );
        let Some(data) = self.get_json(&path).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks =
            parse_tracks(data.pointer("/tracks/items"), |t| model::parse_track(t, Some(&data)));
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let title = data.get("title").and_then(Value::as_str).unwrap_or("Qobuz Album").to_owned();
        let artwork = data.pointer("/image/large").and_then(Value::as_str).map(str::to_owned);
        let author = data.pointer("/artist/name").and_then(Value::as_str).map(str::to_owned);
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "album",
            title,
            tracks,
            format!("https://open.qobuz.com/album/{id}"),
            artwork,
            author,
            total,
        )))
    }

    async fn playlist(&self, id: &str) -> Result<LoadOutcome, String> {
        let path = format!(
            "playlist/get?playlist_id={}&limit={}&offset=0&extra=tracks",
            encode_uri_component(id),
            self.playlist_load_limit
        );
        let Some(data) = self.get_json(&path).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks = parse_tracks(data.pointer("/tracks/items"), |t| model::parse_track(t, None));
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let name = data.get("name").and_then(Value::as_str).unwrap_or("Qobuz Playlist").to_owned();
        let artwork = data.pointer("/images300/0").and_then(Value::as_str).map(str::to_owned);
        let author = data.pointer("/owner/name").and_then(Value::as_str).map(str::to_owned);
        let url = data
            .get("url")
            .and_then(Value::as_str)
            .map_or_else(|| format!("https://open.qobuz.com/playlist/{id}"), str::to_owned);
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "playlist", name, tracks, url, artwork, author, total,
        )))
    }

    async fn artist(&self, id: &str) -> Result<LoadOutcome, String> {
        let Some(data) =
            self.get_json(&format!("artist/page?artist_id={}", encode_uri_component(id))).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks: Vec<Track> = data
            .get("top_tracks")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .take(self.artist_load_limit)
                    .filter_map(|t| model::parse_track(t, None))
                    .collect()
            })
            .unwrap_or_default();
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let name = data
            .pointer("/name/display")
            .and_then(Value::as_str)
            .unwrap_or("Unknown Artist")
            .to_owned();
        let artwork = data
            .pointer("/images/potrait/hash")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|h| format!("https://static.qobuz.com/images/artists/covers/large/{h}.jpg"));
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "artist",
            format!("{name}'s Top Tracks"),
            tracks,
            format!("https://open.qobuz.com/artist/{id}"),
            artwork,
            Some(name),
            total,
        )))
    }

    async fn recommendations(&self, id: &str) -> Result<LoadOutcome, String> {
        let Some(track) =
            self.get_json(&format!("track/get?track_id={}", encode_uri_component(id))).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let artist_id = id_str(track.pointer("/performer/id"))
            .or_else(|| id_str(track.pointer("/artist/id")))
            .unwrap_or_default();
        let creds = self.app_creds().await?;
        let res = self
            .client
            .post(format!("{API_URL}dynamic/suggest"))
            .header("Accept", "application/json")
            .header("x-app-id", &creds.app_id)
            .header("x-user-auth-token", &self.user_token)
            .json(&json!({
                "limit": 50,
                "listened_tracks_ids": [id],
                "track_to_analysed": [{ "track_id": id, "artist_id": artist_id }],
            }))
            .send()
            .await
            .map_err(|e| format!("Qobuz suggest failed: {e}"))?;
        let json: Value = res
            .json()
            .await
            .map_err(|e| format!("invalid Qobuz suggest JSON: {}", e.without_url()))?;
        let tracks: Vec<Track> = json
            .pointer("/tracks/items")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(|t| model::parse_track(t, None)).collect())
            .unwrap_or_default();
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "recommendations",
            String::from("Qobuz Recommendations"),
            tracks,
            format!("https://open.qobuz.com/track/{id}"),
            None,
            None,
            total,
        )))
    }

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier) else {
            return LoadOutcome::Empty;
        };
        let res = match route {
            RouteKind::Search(q) => self.search(&q).await,
            RouteKind::Isrc(code) => self.isrc(&code).await,
            RouteKind::Recommendations(id) => self.recommendations(&id).await,
            RouteKind::Track(id) => self.track(&id).await,
            RouteKind::Album(id) => self.album(&id).await,
            RouteKind::Playlist(id) => self.playlist(&id).await,
            RouteKind::Artist(id) => self.artist(&id).await,
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

#[async_trait]
impl AudioSource for QobuzSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(identifier)
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        self.resolve(identifier).await
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved Qobuz track"))?;
        let creds = self.app_creds().await?;
        let unix_ts = now_ms() / 1_000;
        let sig = model::sign_file_url(&info.identifier, unix_ts, &creds.app_secret);
        let path = format!(
            "track/getFileUrl?request_ts={unix_ts}&request_sig={sig}&track_id={}&format_id=5&intent=stream",
            encode_uri_component(&info.identifier)
        );
        let Some(json) = self.get_json(&path).await? else {
            return Err(String::from("Qobuz track URL returned 404"));
        };
        if json.get("sample").and_then(Value::as_bool) == Some(true) {
            return Err(String::from("Qobuz premium account required for full playback"));
        }
        let stream_url = json
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("Qobuz response missing media URL"))?;
        Ok(ctx.http_input(stream_url))
    }
}
