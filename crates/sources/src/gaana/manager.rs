use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures_util::future::join_all;
use kairo_core::ExceptionSeverity;
use kairo_core::track::{Track, UNKNOWN_AUTHOR};
use serde::Deserialize;
use serde_json::Value;
use songbird::input::Input;

use super::model::{self, API_URL, MAX_TRACKS, ORIGIN, ORIGIN_HOST, STREAM_API, USER_AGENT};
use super::router::{self, RouteKind};
use crate::common::{load_error, playlist_with_meta};
use crate::config::{SourceConfigError, SourcesConfig};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct GaanaOptions {
    stream_key: Option<String>,
    stream_iv: Option<String>,
    stream_quality: String,
    search_limit: usize,
}

impl Default for GaanaOptions {
    fn default() -> Self {
        Self {
            stream_key: None,
            stream_iv: None,
            stream_quality: String::from("high"),
            search_limit: 10,
        }
    }
}

struct StreamCrypto {
    key: [u8; 16],
    iv: [u8; 16],
}

impl GaanaOptions {
    fn resolve_and_validate(&mut self) -> Result<Option<StreamCrypto>, SourceConfigError> {
        if self.stream_key.is_none()
            && let Ok(val) = std::env::var("KAIRO_GAANA_STREAM_KEY")
            && !val.is_empty()
        {
            self.stream_key = Some(val);
        }
        if self.stream_iv.is_none()
            && let Ok(val) = std::env::var("KAIRO_GAANA_STREAM_IV")
            && !val.is_empty()
        {
            self.stream_iv = Some(val);
        }
        match (&self.stream_key, &self.stream_iv) {
            (Some(k), Some(v)) => {
                let key: [u8; 16] = k.as_bytes().try_into().map_err(|_| {
                    SourceConfigError::new(
                        model::SOURCE,
                        "streamKey must contain exactly 16 UTF-8 bytes",
                    )
                })?;
                let iv: [u8; 16] = v.as_bytes().try_into().map_err(|_| {
                    SourceConfigError::new(
                        model::SOURCE,
                        "streamIv must contain exactly 16 UTF-8 bytes",
                    )
                })?;
                Ok(Some(StreamCrypto { key, iv }))
            }
            (Some(_), None) | (None, Some(_)) => Err(SourceConfigError::new(
                model::SOURCE,
                "both streamKey and streamIv must be configured together",
            )),
            (None, None) => Ok(None),
        }
    }
}

pub struct GaanaSource {
    client: crate::outbound::MediaClient,
    stream_crypto: Option<StreamCrypto>,
    stream_quality: String,
    search_limit: usize,
    playlist_load_limit: usize,
    album_load_limit: usize,
    artist_load_limit: usize,
}

pub(crate) fn build(
    cfg: &SourcesConfig,
    ctx: &SourceContext,
) -> Result<Option<GaanaSource>, SourceConfigError> {
    let Some((common, mut opts)) = cfg.provider::<GaanaOptions>(model::SOURCE) else {
        return Ok(None);
    };
    let stream_crypto = opts.resolve_and_validate()?;
    tracing::info!("gaana source ready");
    Ok(Some(GaanaSource {
        client: ctx.http().clone(),
        stream_crypto,
        stream_quality: opts.stream_quality,
        search_limit: opts.search_limit.clamp(1, 50),
        playlist_load_limit: common.playlist_load_limit.clamp(1, MAX_TRACKS),
        album_load_limit: common.album_load_limit.clamp(1, MAX_TRACKS),
        artist_load_limit: common.artist_load_limit.clamp(1, MAX_TRACKS),
    }))
}

impl GaanaSource {
    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier) else {
            return LoadOutcome::Empty;
        };
        let result = match route {
            RouteKind::Search(query) => self.search(&query).await,
            RouteKind::Song(id) => self.song(&id).await,
            RouteKind::Album(id) => self.album(&id).await,
            RouteKind::Playlist(id) => self.playlist(&id).await,
            RouteKind::Artist(id) => self.artist(&id).await,
        };
        match result {
            Ok(outcome) => outcome,
            Err(message) => load_error(message, ExceptionSeverity::Common),
        }
    }

    async fn post_api(&self, url: &str) -> Result<Value, String> {
        let res = self
            .client
            .post(url)
            .header("User-Agent", USER_AGENT)
            .header("Accept", "application/json, text/plain, */*")
            .header("Origin", ORIGIN_HOST)
            .header("Referer", ORIGIN)
            .header("Content-Length", "0")
            .body(Vec::new())
            .send()
            .await
            .map_err(|e| format!("Gaana request failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("Gaana API returned HTTP {}", res.status()));
        }
        res.json::<Value>().await.map_err(|e| format!("invalid Gaana JSON: {}", e.without_url()))
    }

    async fn song_page_track(&self, seokey: &str) -> Result<Option<Track>, String> {
        let res = self
            .client
            .get(format!("https://gaana.com/song/{}", model::encode_query(seokey)))
            .header("User-Agent", USER_AGENT)
            .header("Accept", "text/html,application/xhtml+xml")
            .send()
            .await
            .map_err(|e| format!("Gaana page request failed: {e}"))?;
        if !res.status().is_success() {
            return Ok(None);
        }
        let html =
            res.text().await.map_err(|e| format!("Gaana page body error: {}", e.without_url()))?;
        Ok(model::parse_ssr_song_track(&html)
            .and_then(|v| model::parse_track(&v, &self.stream_quality)))
    }

    async fn detail(&self, kind: &str, value: &str) -> Result<Value, String> {
        let param = if !value.is_empty() && value.chars().all(|c| c.is_ascii_digit()) {
            "id"
        } else {
            "seokey"
        };
        let url = format!(
            "{API_URL}?type={}&{param}={}",
            model::encode_query(kind),
            model::encode_query(value)
        );
        self.post_api(&url).await
    }

    async fn song(&self, seokey: &str) -> Result<LoadOutcome, String> {
        if let Some(track) = self.song_page_track(seokey).await? {
            return Ok(LoadOutcome::Track(track));
        }
        let json = self.detail("songDetail", seokey).await?;
        let Some(first) = json.pointer("/tracks/0") else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::parse_track(first, &self.stream_quality)
            .map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn album(&self, seokey: &str) -> Result<LoadOutcome, String> {
        let json = self.detail("albumDetail", seokey).await?;
        let tracks = parse_tracks(json.get("tracks"), self.album_load_limit, &self.stream_quality);
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let album = json.get("album");
        let name = album
            .and_then(|a| a.get("title"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Gaana Album")
            .to_owned();
        let art = album.and_then(model::artwork);
        let author = album
            .and_then(|a| a.pointer("/artist/0/name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let total = album
            .and_then(|a| a.get("trackcount"))
            .and_then(Value::as_u64)
            .or_else(|| u64::try_from(tracks.len()).ok());
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "album",
            name,
            tracks,
            format!("https://gaana.com/album/{seokey}"),
            art,
            author,
            total,
        )))
    }

    async fn playlist(&self, seokey: &str) -> Result<LoadOutcome, String> {
        let json = self.detail("playlistDetail", seokey).await?;
        let tracks =
            parse_tracks(json.get("tracks"), self.playlist_load_limit, &self.stream_quality);
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let pl = json.get("playlist");
        let name = pl
            .and_then(|p| p.get("title"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Gaana Playlist")
            .to_owned();
        let art = pl.and_then(model::artwork);
        let author = pl
            .and_then(|p| p.get("created_by").or_else(|| p.get("createdby")))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let total = pl
            .and_then(|p| p.get("trackcount"))
            .and_then(Value::as_u64)
            .or_else(|| u64::try_from(tracks.len()).ok());
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "playlist",
            name,
            tracks,
            format!("https://gaana.com/playlist/{seokey}"),
            art,
            author,
            total,
        )))
    }

    async fn artist(&self, seokey: &str) -> Result<LoadOutcome, String> {
        let detail = self.detail("artistDetail", seokey).await?;
        let Some(artist_data) = detail.pointer("/artist/0") else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(artist_id) = model::string_or_int(artist_data, &["artist_id"]) else {
            return Ok(LoadOutcome::Empty);
        };
        let url = format!(
            "{API_URL}?type=artistTrackList&id={}&page=0&order=0&sortBy=popularity&limit={}",
            model::encode_query(&artist_id),
            self.artist_load_limit,
        );
        let json = self.post_api(&url).await?;
        let list = json
            .get("tracks")
            .filter(|v| v.as_array().is_some_and(|a| !a.is_empty()))
            .or_else(|| json.get("entities"));
        let tracks = parse_tracks(list, self.artist_load_limit, &self.stream_quality);
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let name = artist_data
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(UNKNOWN_AUTHOR)
            .to_owned();
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "artist",
            format!("{name}'s Top Tracks"),
            tracks,
            format!("https://gaana.com/artist/{seokey}"),
            model::artwork(artist_data),
            Some(name),
            total,
        )))
    }

    async fn search(&self, query: &str) -> Result<LoadOutcome, String> {
        let url = format!(
            "{API_URL}?type=search&secType=track&keyword={}&country=IN&page=0",
            model::encode_query(query),
        );
        let json = self.post_api(&url).await?;
        let Some(group) = json.get("gr").and_then(Value::as_array).and_then(|groups| {
            groups.iter().find(|g| g.get("ty").and_then(Value::as_str) == Some("Track"))
        }) else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(items) = group.get("gd").and_then(Value::as_array) else {
            return Ok(LoadOutcome::Empty);
        };

        let futures = items.iter().take(self.search_limit).map(|hit| async move {
            if let Some(seokey) = model::string_or_int(hit, &["seokey", "seo"])
                && let Ok(Some(track)) = self.song_page_track(&seokey).await
            {
                return Some(track);
            }
            if let Some(id) = model::string_or_int(hit, &["seokey", "seo", "id"])
                && let Ok(detail) = self.detail("songDetail", &id).await
                && let Some(first) = detail.pointer("/tracks/0")
                && let Some(track) = model::parse_track(first, &self.stream_quality)
            {
                return Some(track);
            }
            model::parse_track(hit, &self.stream_quality)
        });
        let tracks: Vec<Track> = join_all(futures).await.into_iter().flatten().collect();
        Ok(if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) })
    }

    async fn fetch_stream_url(&self, track: &Track, track_id: &str) -> Result<String, String> {
        let crypto = self.stream_crypto.as_ref().ok_or_else(|| {
            String::from("Gaana streamKey/streamIv are not configured for stream decryption")
        })?;

        let info_map = track.plugin_info();
        let now_secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let exp = info_map.get("encryptedUrlExp").and_then(Value::as_u64).unwrap_or(0);
        let fresh = exp == 0 || now_secs.saturating_add(60) < exp;
        if fresh
            && let Some(encrypted) = info_map.get("encryptedUrl").and_then(Value::as_str)
            && let Ok(url) = model::decrypt_stream_path(encrypted, &crypto.key, &crypto.iv)
        {
            return Ok(url);
        }

        let seokey =
            info_map.get("seokey").and_then(Value::as_str).map(str::to_owned).or_else(|| {
                track.info().and_then(|i| i.uri.as_deref()).and_then(|u| match router::route(u) {
                    Some(RouteKind::Song(key)) => Some(key),
                    _ => None,
                })
            });
        if let Some(seokey) = seokey
            && let Ok(Some(refreshed)) = self.song_page_track(&seokey).await
            && let Some(encrypted) =
                refreshed.plugin_info().get("encryptedUrl").and_then(Value::as_str)
            && let Ok(url) = model::decrypt_stream_path(encrypted, &crypto.key, &crypto.iv)
        {
            return Ok(url);
        }

        let body = format!(
            "quality={}&track_id={}&stream_format=mp4",
            model::encode_query(&self.stream_quality),
            model::encode_query(track_id),
        );
        let res = self
            .client
            .post(STREAM_API)
            .header("User-Agent", USER_AGENT)
            .header("Accept", "application/json")
            .header("Origin", ORIGIN_HOST)
            .header("Referer", ORIGIN)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|e| format!("Gaana stream request failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("Gaana stream API returned HTTP {}", res.status()));
        }
        let json: Value = res
            .json()
            .await
            .map_err(|e| format!("invalid Gaana stream JSON: {}", e.without_url()))?;
        if json.get("api_status").and_then(Value::as_str) != Some("success") {
            return Err(String::from("Gaana returned no playable stream URL"));
        }
        let encrypted = json
            .pointer("/data/stream_path")
            .and_then(Value::as_str)
            .ok_or("Gaana stream response missing data.stream_path")?;
        model::decrypt_stream_path(encrypted, &crypto.key, &crypto.iv)
    }
}

fn parse_tracks(array: Option<&Value>, limit: usize, quality: &str) -> Vec<Track> {
    array
        .and_then(Value::as_array)
        .map(|items| {
            items.iter().take(limit).filter_map(|v| model::parse_track(v, quality)).collect()
        })
        .unwrap_or_default()
}

#[async_trait]
impl AudioSource for GaanaSource {
    fn name(&self) -> &'static str {
        model::SOURCE
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(identifier)
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        self.resolve(identifier).await
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved Gaana track"))?;
        let url = self.fetch_stream_url(track, &info.identifier).await?;
        if url.contains(".m3u8") || url.contains("/hls/") {
            Ok(ctx.vod_hls_input_with_headers(
                &url,
                [("User-Agent", USER_AGENT), ("Origin", ORIGIN_HOST), ("Referer", ORIGIN)],
            ))
        } else {
            Ok(ctx.http_input(&url))
        }
    }
}
