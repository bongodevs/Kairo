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

const API_BASE: &str = "https://api.vk.com/method/";
const API_VERSION: &str = "5.199";

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct VkOptions {
    #[serde(alias = "userToken")]
    access_token: Option<String>,
}

pub struct VkMusicSource {
    client: crate::outbound::MediaClient,
    token: String,
    playlist_load_limit: usize,
    artist_load_limit: usize,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<VkMusicSource> {
    let (common, opts) = cfg.provider::<VkOptions>(SOURCE)?;
    let Some(token) = clean_opt(opts.access_token) else {
        tracing::info!("vkmusic skipped: missing accessToken");
        return None;
    };
    tracing::info!("vkmusic source ready");
    Some(VkMusicSource {
        client: ctx.http().clone(),
        token,
        playlist_load_limit: common.playlist_load_limit.max(1),
        artist_load_limit: common.artist_load_limit.max(1),
    })
}

impl VkMusicSource {
    async fn api_get(&self, method: &str, params: &str) -> Result<Value, String> {
        let url = format!("{API_BASE}{method}?v={API_VERSION}{params}&access_token={}", self.token);
        let res = self
            .client
            .get(&url)
            .header("Content-Type", "application/json")
            .send()
            .await
            .map_err(|e| format!("VK Music request failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("VK Music API returned HTTP {}", res.status()));
        }
        let val: Value =
            res.json().await.map_err(|e| format!("invalid VK Music JSON: {}", e.without_url()))?;
        if let Some(msg) = val.pointer("/error/error_msg").and_then(Value::as_str) {
            return Err(format!("VK Music API error: {msg}"));
        }
        Ok(val)
    }

    pub(crate) async fn load_track_lyrics(
        &self,
        track: &Track,
    ) -> Result<Option<crate::lyrics::AudioLyrics>, String> {
        let Some(info) = track.info() else {
            return Ok(None);
        };
        if info.source_name != SOURCE {
            return Ok(None);
        }
        let val =
            self.api_get("audio.getLyrics", &format!("&audio_id={}", info.identifier)).await?;
        let Some(lyrics_obj) = val.pointer("/response/lyrics").filter(|v| v.is_object()) else {
            return Ok(None);
        };
        if let Some(timestamps) = lyrics_obj.get("timestamps").and_then(Value::as_array)
            && !timestamps.is_empty()
        {
            let mut text_parts = Vec::with_capacity(timestamps.len());
            let mut lines = Vec::with_capacity(timestamps.len());
            for item in timestamps {
                let begin = item.get("begin").and_then(Value::as_u64).unwrap_or(0);
                let end = item.get("end").and_then(Value::as_u64).unwrap_or(begin);
                let line_text = item.get("line").and_then(Value::as_str).unwrap_or("").to_owned();
                text_parts.push(line_text.clone());
                lines.push(crate::lyrics::LyricsLine {
                    timestamp: begin,
                    duration: Some(end.saturating_sub(begin)),
                    line: line_text,
                    plugin: serde_json::Map::new(),
                });
            }
            return Ok(Some(crate::lyrics::AudioLyrics {
                source_name: String::from(SOURCE),
                provider: Some(String::from("LyricFind")),
                text: Some(text_parts.join(" ")),
                lines: Some(lines),
                plugin: serde_json::Map::new(),
            }));
        }
        if let Some(raw_lines) = lyrics_obj.get("text").and_then(Value::as_array)
            && !raw_lines.is_empty()
        {
            let mut text_parts = Vec::new();
            let mut lines = Vec::new();
            for item in raw_lines {
                if let Some(line_text) = item.as_str().filter(|s| !s.is_empty()) {
                    text_parts.push(line_text.to_owned());
                    lines.push(crate::lyrics::LyricsLine {
                        timestamp: 0,
                        duration: Some(0),
                        line: line_text.to_owned(),
                        plugin: serde_json::Map::new(),
                    });
                }
            }
            if !lines.is_empty() {
                return Ok(Some(crate::lyrics::AudioLyrics {
                    source_name: String::from(SOURCE),
                    provider: Some(String::from("LyricFind")),
                    text: Some(text_parts.join(" ")),
                    lines: Some(lines),
                    plugin: serde_json::Map::new(),
                }));
            }
        }
        Ok(None)
    }

    async fn search(&self, query: &str) -> Result<LoadOutcome, String> {
        let val = self
            .api_get("audio.search", &format!("&q={}&sort=2", encode_uri_component(query)))
            .await?;
        let tracks = parse_tracks(val.pointer("/response/items"), model::parse_track);
        Ok(if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) })
    }

    async fn track(&self, id: &str) -> Result<LoadOutcome, String> {
        let val = self.api_get("audio.getById", &format!("&audios={id}")).await?;
        let Some(first) = val.pointer("/response/0") else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::parse_track(first).map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn playlist(
        &self,
        owner: &str,
        id: &str,
        access_key: Option<&str>,
    ) -> Result<LoadOutcome, String> {
        let key_param = access_key
            .filter(|k| !k.is_empty())
            .map_or_else(String::new, |k| format!("&access_key={k}"));
        let count = self.playlist_load_limit.saturating_mul(50);
        let items_res = self
            .api_get(
                "audio.get",
                &format!("&owner_id={owner}{key_param}&album_id={id}&count={count}"),
            )
            .await?;
        let tracks = parse_tracks(items_res.pointer("/response/items"), model::parse_track);
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let meta_res = self
            .api_get(
                "audio.getPlaylistById",
                &format!("&owner_id={owner}{key_param}&playlist_id={id}"),
            )
            .await?;
        let info = meta_res.get("response").unwrap_or(&Value::Null);
        let title = info.get("title").and_then(Value::as_str).unwrap_or("VK Playlist").to_owned();
        let kind_str =
            if info.get("type").and_then(Value::as_u64) == Some(1) { "album" } else { "playlist" };
        let artwork = info
            .pointer("/photo/photo_600")
            .or_else(|| info.pointer("/thumbs/0/photo_600"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let author = info
            .get("main_artists")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| a.get("name").and_then(Value::as_str))
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|s| !s.is_empty());
        let suffix = access_key.map_or_else(String::new, |k| format!("_{k}"));
        let url = format!("https://vk.com/music/{kind_str}/{owner}_{id}{suffix}");
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            kind_str, title, tracks, url, artwork, author, total,
        )))
    }

    async fn artist(&self, id: &str) -> Result<LoadOutcome, String> {
        let count = self.artist_load_limit.saturating_mul(20);
        let items_res = self
            .api_get("audio.getAudiosByArtist", &format!("&artist_id={id}&count={count}"))
            .await?;
        let tracks = parse_tracks(items_res.pointer("/response/items"), model::parse_track);
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let info_res = self.api_get("audio.getArtistById", &format!("&artist_id={id}")).await?;
        let info = info_res.get("response").unwrap_or(&Value::Null);
        let name = info.get("name").and_then(Value::as_str).unwrap_or("Artist").to_owned();
        let domain = info.get("domain").and_then(Value::as_str).unwrap_or(id);
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "artist",
            format!("{name}'s Top Tracks"),
            tracks,
            format!("https://vk.com/artist/{domain}"),
            None,
            Some(name),
            total,
        )))
    }

    async fn recommendations(&self, id: &str) -> Result<LoadOutcome, String> {
        let val = self
            .api_get("audio.getRecommendations", &format!("&target_audio={id}&count=50"))
            .await?;
        let tracks = parse_tracks(val.pointer("/response/items"), model::parse_track);
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "recommendations",
            String::from("VK Music Recommendations"),
            tracks,
            format!("https://vk.com/audio{id}"),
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
            RouteKind::Recommendations(id) => self.recommendations(&id).await,
            RouteKind::Track(id) => self.track(&id).await,
            RouteKind::Playlist { owner, id, access_key } => {
                self.playlist(&owner, &id, access_key.as_deref()).await
            }
            RouteKind::Artist(id) => self.artist(&id).await,
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

#[async_trait]
impl AudioSource for VkMusicSource {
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
        use crate::search::{AudioSearchResult, SearchType};

        let Some(RouteKind::Search(term)) = router::route(query) else {
            return Ok(None);
        };
        let encoded = encode_uri_component(&term);
        let mut out = AudioSearchResult::default();
        if types.contains(SearchType::Album) {
            let val = self.api_get("audio.searchAlbums", &format!("&q={encoded}&count=20")).await?;
            out.albums = model::parse_playlist_stubs(val.pointer("/response/items"), "album");
        }
        if types.contains(SearchType::Artist) {
            let val =
                self.api_get("audio.searchArtists", &format!("&q={encoded}&count=20")).await?;
            out.artists = model::parse_artist_stubs(val.pointer("/response/items"));
        }
        if types.contains(SearchType::Playlist) {
            let val =
                self.api_get("audio.searchPlaylists", &format!("&q={encoded}&count=20")).await?;
            out.playlists = model::parse_playlist_stubs(val.pointer("/response/items"), "playlist");
        }
        if types.contains(SearchType::Track) {
            let val = self.api_get("audio.search", &format!("&q={encoded}&sort=2")).await?;
            out.tracks = parse_tracks(val.pointer("/response/items"), model::parse_track);
        }
        Ok(Some(out))
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved VK track"))?;
        let val = self.api_get("audio.getById", &format!("&audios={}", info.identifier)).await?;
        let url = val
            .pointer("/response/0/url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("VK track missing playable URL"))?;
        Ok(ctx.http_input(url))
    }
}

#[cfg(test)]
#[tokio::test]
async fn redaction_covers_provider_load_errors() {
    use reqwest::dns::{Name, Resolve, Resolving};
    use std::sync::Arc;
    struct Offline;
    impl Resolve for Offline {
        fn resolve(&self, _: Name) -> Resolving {
            Box::pin(async { Err(std::io::Error::other("fixture offline").into()) })
        }
    }
    let _ = rustls_rustcrypto::provider().install_default();
    let client =
        reqwest::Client::builder().no_proxy().dns_resolver(Arc::new(Offline)).build().unwrap();
    let source = VkMusicSource {
        client: crate::outbound::MediaClient::fixture_transport(client),
        token: "fake-provider-marker".into(),
        playlist_load_limit: 1,
        artist_load_limit: 1,
    };
    let LoadOutcome::Error { message, cause, .. } = source.resolve("vksearch:fixture").await else {
        panic!("expected a load error")
    };
    assert!(message.contains("VK Music request failed"));
    for field in [message, cause] {
        assert!(!field.contains("fake-provider-marker") && !field.contains(API_BASE));
    }
}
