use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use serde::Deserialize;
use serde_json::Value;
use songbird::input::Input;

use super::model::{self, SOURCE};
use super::router::{self, RouteKind};
use crate::common::{
    clean_opt, encode_uri_component, load_error, parse_tracks, playlist_with_meta,
};
use crate::config::SourcesConfig;
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const API_BASE: &str = "https://api.music.yandex.net";
const API_UA: &str = "Yandex-Music-API";
const CLIENT_HEADER: &str = "YandexMusicAndroid/24023621";

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct YandexOptions {
    #[serde(alias = "accessToken")]
    token: Option<String>,
}

pub struct YandexMusicSource {
    client: crate::outbound::MediaClient,
    token: String,
    playlist_load_limit: usize,
    album_load_limit: usize,
    artist_load_limit: usize,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<YandexMusicSource> {
    let (common, opts) = cfg.provider::<YandexOptions>(SOURCE)?;
    let Some(token) = clean_opt(opts.token) else {
        tracing::info!("yandexmusic skipped: missing token");
        return None;
    };
    tracing::info!("yandexmusic source ready");
    Some(YandexMusicSource {
        client: ctx.http().clone(),
        token,
        playlist_load_limit: common.playlist_load_limit.max(1),
        album_load_limit: common.album_load_limit.max(1),
        artist_load_limit: common.artist_load_limit.max(1),
    })
}

impl YandexMusicSource {
    async fn get_json(&self, path: &str) -> Result<Option<Value>, String> {
        let res = self
            .client
            .get(format!("{API_BASE}{path}"))
            .header("Accept", "application/json")
            .header("Authorization", format!("OAuth {}", self.token))
            .header("User-Agent", API_UA)
            .header("X-Yandex-Music-Client", CLIENT_HEADER)
            .send()
            .await
            .map_err(|e| format!("Yandex Music API failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(format!("Yandex Music API returned HTTP {}", res.status()));
        }
        let val = res
            .json::<Value>()
            .await
            .map_err(|e| format!("invalid Yandex Music JSON: {}", e.without_url()))?;
        Ok(Some(val))
    }

    pub(crate) async fn load_track_lyrics(
        &self,
        track: &Track,
    ) -> Result<Option<crate::lyrics::AudioLyrics>, String> {
        use base64::Engine as _;
        use hmac::{Hmac, Mac};
        use sha2::Sha256;

        let Some(info) = track.info() else {
            return Ok(None);
        };
        if info.source_name != SOURCE {
            return Ok(None);
        }
        let ts_secs = crate::common::now_ms() / 1_000;
        let msg = format!("{}{ts_secs}", info.identifier);
        let mut mac = Hmac::<Sha256>::new_from_slice(b"p93jhgh689SBReK6ghtw62")
            .map_err(|e| format!("Yandex HMAC key error: {e}"))?;
        mac.update(msg.as_bytes());
        let sig = base64::engine::general_purpose::STANDARD.encode(mac.finalize().into_bytes());
        let path = format!(
            "/tracks/{}/lyrics?format=LRC&timeStamp={ts_secs}&sign={}",
            info.identifier,
            encode_uri_component(&sig)
        );
        let Some(data) = self.get_json(&path).await? else {
            return Ok(None);
        };
        let Some(result) = data.get("result").filter(|v| v.is_object()) else {
            return Ok(None);
        };
        let Some(download_url) = result.get("downloadUrl").and_then(Value::as_str) else {
            return Ok(None);
        };
        let provider = result
            .pointer("/major/name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let lrc_text = self
            .client
            .get(download_url)
            .header("User-Agent", API_UA)
            .send()
            .await
            .map_err(|e| format!("Yandex LRC download failed: {e}"))?
            .text()
            .await
            .map_err(|e| format!("Yandex LRC body error: {}", e.without_url()))?;
        let duration_ms = info.length.map(kairo_core::Millis::get);
        let (text, lines) = crate::lyrics::parse_lrc_lines(&lrc_text, duration_ms, true, true);
        if lines.is_empty() && text.is_none() {
            return Ok(None);
        }
        Ok(Some(crate::lyrics::AudioLyrics {
            source_name: String::from(SOURCE),
            provider,
            text,
            lines: (!lines.is_empty()).then_some(lines),
            plugin: serde_json::Map::new(),
        }))
    }

    async fn search(&self, query: &str) -> Result<LoadOutcome, String> {
        let path = format!("/search?text={}&type=track&page=0", encode_uri_component(query));
        let Some(data) = self.get_json(&path).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks =
            parse_tracks(data.pointer("/result/tracks/results"), |i| model::parse_track(i, "com"));
        Ok(if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) })
    }

    async fn track(&self, id: &str, domain: &str) -> Result<LoadOutcome, String> {
        let Some(data) = self.get_json(&format!("/tracks/{id}")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(item) = data.pointer("/result/0") else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::parse_track(item, domain).map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn album(&self, id: &str, domain: &str) -> Result<LoadOutcome, String> {
        let page_size = self.album_load_limit.saturating_mul(50);
        let Some(data) =
            self.get_json(&format!("/albums/{id}/with-tracks?page-size={page_size}")).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(result) = data.get("result") else {
            return Ok(LoadOutcome::Empty);
        };
        let mut tracks = Vec::new();
        for volume in result.get("volumes").and_then(Value::as_array).into_iter().flatten() {
            for item in volume.as_array().into_iter().flatten() {
                if let Some(t) = model::parse_track(item, domain) {
                    tracks.push(t);
                }
            }
        }
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let title =
            result.get("title").and_then(Value::as_str).unwrap_or("Yandex Album").to_owned();
        let author = result.pointer("/artists/0/name").and_then(Value::as_str).map(str::to_owned);
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "album",
            title,
            tracks,
            format!("https://music.yandex.{domain}/album/{id}"),
            model::cover_uri(result),
            author,
            total,
        )))
    }

    async fn artist(&self, id: &str, domain: &str) -> Result<LoadOutcome, String> {
        let page_size = self.artist_load_limit.saturating_mul(10);
        let Some(tracks_data) =
            self.get_json(&format!("/artists/{id}/tracks?page-size={page_size}")).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks =
            parse_tracks(tracks_data.pointer("/result/tracks"), |i| model::parse_track(i, domain));
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let info = self.get_json(&format!("/artists/{id}")).await?.unwrap_or(Value::Null);
        let artist_obj = info.pointer("/result/artist").unwrap_or(&Value::Null);
        let name = artist_obj
            .get("name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown Artist")
            .to_owned();
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "artist",
            format!("{name}'s Top Tracks"),
            tracks,
            format!("https://music.yandex.{domain}/artist/{id}"),
            model::cover_uri(artist_obj),
            Some(name),
            total,
        )))
    }

    async fn playlist(&self, path: &str, url: String, domain: &str) -> Result<LoadOutcome, String> {
        let Some(data) = self.get_json(path).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(result) = data.get("result") else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks = parse_tracks(result.get("tracks"), |i| model::parse_track(i, domain));
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let owner = result
            .pointer("/owner/name")
            .or_else(|| result.pointer("/owner/login"))
            .and_then(Value::as_str)
            .unwrap_or("Yandex");
        let kind_num = result.get("kind").and_then(Value::as_u64);
        let title = if kind_num == Some(3) {
            format!("{owner}'s liked songs")
        } else {
            result.get("title").and_then(Value::as_str).unwrap_or("Yandex Playlist").to_owned()
        };
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "playlist",
            title,
            tracks,
            url,
            model::cover_uri(result),
            Some(owner.to_owned()),
            total,
        )))
    }

    async fn recommendations(&self, id: &str) -> Result<LoadOutcome, String> {
        let Some(data) = self.get_json(&format!("/tracks/{id}/similar")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks =
            parse_tracks(data.pointer("/result/similarTracks"), |i| model::parse_track(i, "com"));
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "recommendations",
            String::from("Yandex Music Recommendations"),
            tracks,
            format!("https://music.yandex.com/track/{id}"),
            None,
            None,
            total,
        )))
    }

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier) else {
            return LoadOutcome::Empty;
        };
        let page_size = self.playlist_load_limit.saturating_mul(100);
        let res = match route {
            RouteKind::Search(q) => self.search(&q).await,
            RouteKind::Recommendations(id) => self.recommendations(&id).await,
            RouteKind::Track { id, domain } => self.track(&id, &domain).await,
            RouteKind::Album { id, domain } => self.album(&id, &domain).await,
            RouteKind::Artist { id, domain } => self.artist(&id, &domain).await,
            RouteKind::PlaylistUser { user, kind, domain } => {
                let path = format!(
                    "/users/{user}/playlists/{kind}?page-size={page_size}&rich-tracks=true"
                );
                let url = format!("https://music.yandex.{domain}/users/{user}/playlists/{kind}");
                self.playlist(&path, url, &domain).await
            }
            RouteKind::PlaylistUuid { uuid, domain } => {
                let path = format!("/playlist/{uuid}?page-size={page_size}&rich-tracks=true");
                let url = format!("https://music.yandex.{domain}/playlists/{uuid}");
                self.playlist(&path, url, &domain).await
            }
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

#[async_trait]
impl AudioSource for YandexMusicSource {
    fn name(&self) -> &'static str {
        SOURCE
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
        let Some(RouteKind::Search(term)) = router::route(query) else {
            return Ok(None);
        };
        let path = format!("/search?text={}&type=all&page=0", encode_uri_component(&term));
        let Some(data) = self.get_json(&path).await? else {
            return Ok(None);
        };
        Ok(Some(model::parse_search_result(&data, types)))
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved Yandex track"))?;
        let Some(data) =
            self.get_json(&format!("/tracks/{}/download-info", info.identifier)).await?
        else {
            return Err(String::from("Yandex track download-info returned 404"));
        };
        let best_url = data
            .get("result")
            .and_then(Value::as_array)
            .and_then(|arr| {
                arr.iter()
                    .filter(|item| item.get("codec").and_then(Value::as_str) == Some("mp3"))
                    .max_by_key(|item| {
                        item.get("bitrateInKbps").and_then(Value::as_u64).unwrap_or(0)
                    })
                    .and_then(|item| item.get("downloadInfoUrl").and_then(Value::as_str))
            })
            .ok_or_else(|| String::from("Yandex Music MP3 stream unavailable"))?;
        let xml = self
            .client
            .get(best_url)
            .header("Accept", "application/json")
            .header("Authorization", format!("OAuth {}", self.token))
            .send()
            .await
            .map_err(|e| format!("Yandex XML fetch failed: {e}"))?
            .text()
            .await
            .map_err(|e| format!("Yandex XML read failed: {}", e.without_url()))?;
        let stream_url = model::build_mp3_url(&xml)?;
        Ok(ctx.http_input(&stream_url))
    }
}
