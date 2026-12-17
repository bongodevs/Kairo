use std::fmt;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use serde::Deserialize;
use serde_json::{Value, json};
use songbird::input::Input;

use super::model::{self, MAX_TRACKS};
use super::router::{self, RouteKind};
use crate::config::SourcesConfig;
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const EMBED_URL: &str = "https://open.spotify.com/embed/track/4cOdK2wGLETKBW3PvgPWqT";
const PARTNER_API: &str = "https://api-partner.spotify.com/pathfinder/v1/query";
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.6998.178 Spotify/1.2.65.255 Safari/537.36";
const APP_VERSION: &str = "1.2.80.289.gd6b01cc3";
const TOKEN_SKEW_MS: u64 = 30_000;

const SEARCH_HASH: &str = "fcad5a3e0d5af727fb76966f06971c19cfa2275e6ff7671196753e008611873c";
const REC_HASH: &str = "c77098ee9d6ee8ad3eb844938722db60570d040b49f41f5ec6e7be9160a7c86b";
const TRACK_HASH: &str = "612585ae06ba435ad26369870deaae23b5c8800a256cd8a57e08eddc25a37294";
const PLAYLIST_HASH: &str = "bb67e0af06e8d6f52b531f97468ee4acd44cd0f82b988e15c2ea47b1148efc77";
const ALBUM_HASH: &str = "b9bfabef66ed756e5e13f68a942deb60bd4125ec1f1be8cc42769dc0259b4b10";
const ARTIST_HASH: &str = "35648a112beb1794e39ab931365f6ae4a8d45e65396d641eeda94e4003d41497";

#[derive(Clone)]
struct CachedToken {
    value: String,
    expires_at_ms: u64,
}

pub struct SpotifySource {
    client: reqwest::Client,
    sp_dc: Option<String>,
    playlist_load_limit: usize,
    album_load_limit: usize,
    mirrors: Vec<String>,
    token: Mutex<Option<CachedToken>>,
}

#[derive(Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SpotifyConfig {
    pub enabled: bool,
    pub sp_dc: Option<String>,
    pub playlist_load_limit: usize,
    pub album_load_limit: usize,
}

impl Default for SpotifyConfig {
    fn default() -> Self {
        Self { enabled: true, sp_dc: None, playlist_load_limit: 6, album_load_limit: 6 }
    }
}

impl fmt::Debug for SpotifyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SpotifyConfig")
            .field("enabled", &self.enabled)
            .field("sp_dc", &self.sp_dc.as_ref().map(|_| "<redacted>"))
            .field("playlist_load_limit", &self.playlist_load_limit)
            .field("album_load_limit", &self.album_load_limit)
            .finish()
    }
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<SpotifySource> {
    let spotify_cfg = cfg
        .section::<SpotifyConfig>(model::SOURCE)
        .unwrap_or_else(|err| {
            tracing::warn!(%err, "invalid [sources.spotify] config; using defaults");
            None
        })
        .unwrap_or_default();
    SpotifySource::with_client(&spotify_cfg, cfg.mirrors_for(model::SOURCE), ctx.http().clone())
}

impl SpotifySource {
    fn with_client(
        cfg: &SpotifyConfig,
        mirrors: Vec<String>,
        client: reqwest::Client,
    ) -> Option<Self> {
        if !cfg.enabled {
            return None;
        }
        tracing::info!("spotify source ready");
        Some(Self {
            client,
            sp_dc: cfg.sp_dc.clone().filter(|s| !s.trim().is_empty()),
            playlist_load_limit: cfg.playlist_load_limit.max(1),
            album_load_limit: cfg.album_load_limit.max(1),
            mirrors,
            token: Mutex::new(None),
        })
    }

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier) else {
            return LoadOutcome::Empty;
        };
        let result = match route.kind {
            RouteKind::Search(q) => self.search(&q, route.preview).await,
            RouteKind::Recommendations(id) => self.recommendations(&id, route.preview).await,
            RouteKind::ShareUrl(url) => self.resolve_share(&url, route.preview).await,
            RouteKind::Track(id) => self.track(&id, route.preview).await,
            RouteKind::Album(id) => self.album(&id, route.preview).await,
            RouteKind::Playlist(id) => self.playlist(&id, route.preview).await,
            RouteKind::Artist(id) => self.artist(&id, route.preview).await,
        };
        match result {
            Ok(outcome) => outcome,
            Err(message) => LoadOutcome::Error {
                message: message.clone(),
                severity: ExceptionSeverity::Common,
                cause: message,
            },
        }
    }

    async fn resolve_share(&self, url: &str, preview: bool) -> Result<LoadOutcome, String> {
        let res = self
            .client
            .get(url)
            .header("User-Agent", WEB_UA)
            .send()
            .await
            .map_err(|e| format!("Spotify share redirect failed: {e}"))?;
        let final_url = res.url().as_str().to_owned();
        if router::route(&final_url).is_some_and(|r| !matches!(r.kind, RouteKind::ShareUrl(_))) {
            let prefixed = if preview { format!("spprev:{final_url}") } else { final_url };
            return Ok(Box::pin(self.resolve(&prefixed)).await);
        }
        Ok(LoadOutcome::Empty)
    }

    async fn access_token(&self) -> Result<String, String> {
        let now = now_ms();
        if let Some(cached) = self.token.lock().unwrap_or_else(|e| e.into_inner()).as_ref().cloned()
            && now.saturating_add(TOKEN_SKEW_MS) < cached.expires_at_ms
        {
            return Ok(cached.value);
        }
        let mut req = self.client.get(EMBED_URL).header("User-Agent", WEB_UA);
        if let Some(sp_dc) = &self.sp_dc {
            req = req.header("Cookie", format!("sp_dc={sp_dc}"));
        }
        let res = req.send().await.map_err(|e| format!("Spotify token request failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("Spotify embed page returned HTTP {}", res.status()));
        }
        let html = res.text().await.map_err(|e| format!("Spotify embed body error: {e}"))?;
        let (value, expires_at_ms) = model::extract_embed_session(&html)?;
        let exp = if expires_at_ms > now { expires_at_ms } else { now.saturating_add(300_000) };
        *self.token.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(CachedToken { value: value.clone(), expires_at_ms: exp });
        Ok(value)
    }

    async fn query(&self, operation: &str, hash: &str, variables: Value) -> Result<Value, String> {
        let payload = model::persisted_query(operation, hash, variables);
        for attempt in 0..2 {
            let token = self.access_token().await?;
            let res = self
                .client
                .post(PARTNER_API)
                .header("User-Agent", WEB_UA)
                .header("Spotify-App-Version", APP_VERSION)
                .header("Referer", "https://open.spotify.com/")
                .bearer_auth(token)
                .json(&payload)
                .send()
                .await
                .map_err(|e| format!("Spotify request failed: {e}"))?;
            if res.status().as_u16() == 401 && attempt == 0 {
                *self.token.lock().unwrap_or_else(|e| e.into_inner()) = None;
                continue;
            }
            if !res.status().is_success() {
                return Err(format!("Spotify partner API returned HTTP {}", res.status()));
            }
            return res.json::<Value>().await.map_err(|e| format!("invalid Spotify JSON: {e}"));
        }
        Err(String::from("Spotify authentication failed"))
    }

    async fn search(&self, query: &str, preview: bool) -> Result<LoadOutcome, String> {
        let data = self
            .query(
                "searchDesktop",
                SEARCH_HASH,
                json!({
                    "searchTerm": query,
                    "offset": 0,
                    "limit": 10,
                    "numberOfTopResults": 5,
                    "includeAudiobooks": false,
                    "includeArtistHasConcertsField": false,
                    "includePreReleases": true,
                    "includeAuthors": false,
                }),
            )
            .await?;
        let tracks: Vec<Track> = data
            .pointer("/data/searchV2/tracksV2/items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|i| model::parse_track(i, preview, None, None, None))
                    .collect()
            })
            .unwrap_or_default();
        Ok(if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) })
    }

    async fn recommendations(&self, id: &str, preview: bool) -> Result<LoadOutcome, String> {
        let data = self
            .query(
                "internalLinkRecommenderTrack",
                REC_HASH,
                json!({ "uri": format!("spotify:track:{id}") }),
            )
            .await?;
        let items = data
            .pointer("/data/internalLinkRecommenderTrack/items")
            .or_else(|| data.pointer("/data/seoRecommendedTrack/items"))
            .and_then(Value::as_array);
        let tracks: Vec<Track> = items
            .map(|list| {
                list.iter()
                    .filter_map(|i| model::parse_track(i, preview, None, None, None))
                    .collect()
            })
            .unwrap_or_default();
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        Ok(LoadOutcome::Playlist(model::playlist_with_meta(
            String::from("Spotify Recommendations"),
            tracks,
            format!("https://open.spotify.com/track/{id}"),
            None,
            None,
            None,
        )))
    }

    async fn track(&self, id: &str, preview: bool) -> Result<LoadOutcome, String> {
        let data = self
            .query("getTrack", TRACK_HASH, json!({ "uri": format!("spotify:track:{id}") }))
            .await?;
        let Some(union) = data.pointer("/data/trackUnion") else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::parse_track(union, preview, None, None, None)
            .map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn playlist(&self, id: &str, preview: bool) -> Result<LoadOutcome, String> {
        const PAGE: usize = 100;
        let max_items = self.playlist_load_limit.saturating_mul(PAGE).min(MAX_TRACKS);
        let mut tracks = Vec::new();
        let mut name = String::from("Spotify Playlist");
        let mut image = None;
        let mut owner = None;
        let mut total = None;

        for page_idx in 0..self.playlist_load_limit {
            let offset = page_idx * PAGE;
            if tracks.len() >= max_items {
                break;
            }
            let data = self
                .query(
                    "fetchPlaylist",
                    PLAYLIST_HASH,
                    json!({
                        "uri": format!("spotify:playlist:{id}"),
                        "offset": offset,
                        "limit": PAGE,
                        "enableWatchFeedEntrypoint": false,
                    }),
                )
                .await?;
            let Some(pl) = data.pointer("/data/playlistV2") else {
                break;
            };
            if page_idx == 0 {
                if let Some(n) = pl.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    name = n.to_owned();
                }
                image = model::best_image(pl.pointer("/images/items/0/sources"));
                owner = pl.pointer("/ownerV2/data/name").and_then(Value::as_str).map(str::to_owned);
                total = pl.pointer("/content/totalCount").and_then(Value::as_u64);
            }
            let Some(items) = pl.pointer("/content/items").and_then(Value::as_array) else {
                break;
            };
            let count = items.len();
            for item in items {
                if tracks.len() >= max_items {
                    break;
                }
                if let Some(track) = model::parse_track(item, preview, None, None, None) {
                    tracks.push(track);
                }
            }
            if count < PAGE {
                break;
            }
        }
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        Ok(LoadOutcome::Playlist(model::playlist_with_meta(
            name,
            tracks,
            format!("https://open.spotify.com/playlist/{id}"),
            image,
            owner,
            total,
        )))
    }

    async fn album(&self, id: &str, preview: bool) -> Result<LoadOutcome, String> {
        const PAGE: usize = 50;
        let max_items = self.album_load_limit.saturating_mul(PAGE).min(MAX_TRACKS);
        let mut tracks = Vec::new();
        let mut name = String::from("Spotify Album");
        let album_url = format!("https://open.spotify.com/album/{id}");
        let mut image = None;
        let mut artist = None;
        let mut total = None;

        for page_idx in 0..self.album_load_limit {
            let offset = page_idx * PAGE;
            if tracks.len() >= max_items {
                break;
            }
            let data = self
                .query(
                    "getAlbum",
                    ALBUM_HASH,
                    json!({ "uri": format!("spotify:album:{id}"), "offset": offset, "limit": PAGE }),
                )
                .await?;
            let Some(al) = data.pointer("/data/albumUnion") else {
                break;
            };
            if page_idx == 0 {
                if let Some(n) = al.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    name = n.to_owned();
                }
                image = model::best_image(al.pointer("/coverArt/sources"))
                    .or_else(|| model::best_image(al.pointer("/images/items/0/sources")));
                artist = al
                    .pointer("/artists/items/0/profile/name")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                total = al.pointer("/tracksV2/totalCount").and_then(Value::as_u64);
            }
            let items = al
                .pointer("/tracksV2/items")
                .or_else(|| al.pointer("/tracks/items"))
                .and_then(Value::as_array);
            let Some(items) = items else {
                break;
            };
            let count = items.len();
            for item in items {
                if tracks.len() >= max_items {
                    break;
                }
                if let Some(track) = model::parse_track(
                    item,
                    preview,
                    Some(&name),
                    Some(&album_url),
                    image.as_deref(),
                ) {
                    tracks.push(track);
                }
            }
            if count < PAGE {
                break;
            }
        }
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        Ok(LoadOutcome::Playlist(model::playlist_with_meta(
            name, tracks, album_url, image, artist, total,
        )))
    }

    async fn artist(&self, id: &str, preview: bool) -> Result<LoadOutcome, String> {
        let data = self
            .query(
                "queryArtistOverview",
                ARTIST_HASH,
                json!({
                    "uri": format!("spotify:artist:{id}"),
                    "locale": "en",
                    "includePrerelease": true,
                }),
            )
            .await?;
        let Some(ar) = data.pointer("/data/artistUnion") else {
            return Ok(LoadOutcome::Empty);
        };
        let artist_name = ar
            .pointer("/profile/name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Unknown Artist");
        let image = model::best_image(ar.pointer("/visuals/avatarImage/sources"))
            .or_else(|| model::best_image(ar.pointer("/visuals/avatar/sources")));
        let tracks: Vec<Track> = ar
            .pointer("/discography/topTracks/items")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|i| model::parse_track(i, preview, None, None, None))
                    .collect()
            })
            .unwrap_or_default();
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(model::playlist_with_meta(
            format!("{artist_name}'s Top Tracks"),
            tracks,
            format!("https://open.spotify.com/artist/{id}"),
            image,
            Some(artist_name.to_owned()),
            total,
        )))
    }
}

#[async_trait]
impl AudioSource for SpotifySource {
    fn name(&self) -> &'static str {
        model::SOURCE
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
        Err(String::from("spotify tracks require mirror playback via SourceRegistry"))
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
