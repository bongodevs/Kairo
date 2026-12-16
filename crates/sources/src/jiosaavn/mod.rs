pub mod model;
#[cfg(test)]
mod model_tests;

use std::sync::LazyLock;
use std::time::Duration;

use kairo_core::ExceptionSeverity;
use kairo_core::track::{Playlist, Track};
use regex::Regex;
use serde::de::DeserializeOwned;
use serde_json::Value;

use self::model::{ApiResponse, MAX_TRACKS, MediaResponse};
use crate::LoadOutcome;
use crate::config::JioSaavnConfig;

const DEFAULT_ENDPOINT: &str = "https://www.jiosaavn.com/api.php";
const PREVIEW_PREFIX: &str = "jsprev:";
const SEARCH_PREFIX: &str = "jssearch:";
const SOURCE_PREFIX: &str = "jiosaavn:";
const RECOMMENDATIONS_PREFIX: &str = "jsrec:";

static ITEM_URL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"^https://www\.jiosaavn\.com/(album|featured|song|s/playlist|artist)/[^/?#]+/([A-Za-z0-9_,\-]+)(?:[?#].*)?$",
    )
    .ok()
});

pub(crate) enum JioSaavnOpen {
    Url(String),
    Mirror { title: String, author: String, isrc: Option<String> },
}

pub struct JioSaavnSource {
    client: reqwest::Client,
    endpoint: String,
    secret_key: Option<[u8; 8]>,
    artist_top_tracks: usize,
    mirror: bool,
}

impl JioSaavnSource {
    pub fn from_config(cfg: &JioSaavnConfig, timeout: Duration) -> Option<Self> {
        if !cfg.enabled {
            return None;
        }
        let secret_key = cfg.secret_key.as_deref().and_then(|raw| raw.as_bytes().try_into().ok());
        tracing::info!(
            direct_decrypt = secret_key.is_some(),
            mirror = cfg.mirror,
            "jiosaavn source ready"
        );
        let client = reqwest::Client::builder().timeout(timeout).build().unwrap_or_default();
        Some(Self {
            client,
            endpoint: cfg.endpoint.clone().unwrap_or_else(|| String::from(DEFAULT_ENDPOINT)),
            secret_key,
            artist_top_tracks: cfg.artist_top_tracks.min(MAX_TRACKS),
            mirror: cfg.mirror,
        })
    }

    pub(crate) fn matches(identifier: &str) -> bool {
        route(identifier).is_some()
    }

    pub(crate) async fn load(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = route(identifier) else {
            return LoadOutcome::Empty;
        };
        let result = match route.kind {
            RouteKind::Search(query) => self.search(&query, route.preview).await,
            RouteKind::Recommendations(id) => self.recommendations(&id).await,
            RouteKind::Song(id) => self.song(&id, route.preview).await,
            RouteKind::Album(id) => {
                self.collection(&id, "album", Collection::Album, route.preview).await
            }
            RouteKind::Playlist(id) => {
                self.collection(&id, "playlist", Collection::Playlist, route.preview).await
            }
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

    pub(crate) fn resolve_open(
        &self,
        track: &Track,
        allow_mirror: bool,
    ) -> Result<JioSaavnOpen, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved JioSaavn track"))?;
        if is_preview(track)? {
            return preview_url(track).map(JioSaavnOpen::Url);
        }
        if allow_mirror && self.mirror {
            return Ok(JioSaavnOpen::Mirror {
                title: info.title.clone(),
                author: info.author.clone(),
                isrc: info.isrc.clone(),
            });
        }
        Err(String::from("direct URL lookup required"))
    }

    pub async fn resolve_direct_url(&self, identifier: &str) -> Result<String, String> {
        let key = self.secret_key.as_ref().ok_or_else(|| {
            String::from("JioSaavn secretKey is not configured for direct stream decryption")
        })?;
        let response: MediaResponse =
            self.api_get("song.getDetails", &[("pids", identifier)]).await?;
        let details = response.get(identifier).ok_or_else(|| model::missing("media details"))?;
        let mut media_url = model::decrypt_media_url(&details.encrypted_media_url, key)?;
        if details.high_quality() {
            media_url = media_url.replace("_96.mp4", "_320.mp4");
        }
        Ok(media_url)
    }

    async fn api_get<T: DeserializeOwned>(
        &self,
        call: &str,
        parameters: &[(&str, &str)],
    ) -> Result<T, String> {
        let url = model::api_url(&self.endpoint, call, parameters);
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|err| format!("JioSaavn request failed: {err}"))?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("JioSaavn API returned HTTP {status}"));
        }
        response.json::<T>().await.map_err(|err| format!("JioSaavn response decode failed: {err}"))
    }

    async fn search(&self, query: &str, preview: bool) -> Result<LoadOutcome, String> {
        let response: ApiResponse =
            self.api_get("search.getResults", &[("includeMetaTags", "1"), ("q", query)]).await?;
        let tracks = model::tracks(response.results, false, preview)?;
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        Ok(LoadOutcome::Search(tracks))
    }

    async fn song(&self, id: &str, preview: bool) -> Result<LoadOutcome, String> {
        let response = self.metadata(id, "song", &[]).await?;
        let Some(item) = response.songs.into_iter().next() else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(LoadOutcome::Track(model::build_track(item, true, preview)?))
    }

    async fn collection(
        &self,
        id: &str,
        kind: &str,
        collection: Collection,
        preview: bool,
    ) -> Result<LoadOutcome, String> {
        let limit = MAX_TRACKS.to_string();
        let response = if kind == "playlist" {
            self.metadata(id, kind, &[("n", limit.as_str())]).await?
        } else {
            self.metadata(id, kind, &[]).await?
        };
        let tracks = model::tracks(response.list, true, preview)?;
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let fallback = match collection {
            Collection::Album => "JioSaavn Album",
            Collection::Playlist => "JioSaavn Playlist",
        };
        let name = model::collection_name(response.title, fallback)?;
        Ok(LoadOutcome::Playlist(Playlist::new(name, tracks)))
    }

    async fn artist(&self, id: &str, preview: bool) -> Result<LoadOutcome, String> {
        let limit = self.artist_top_tracks.to_string();
        let response = self.metadata(id, "artist", &[("n_song", limit.as_str())]).await?;
        let tracks = model::tracks(response.top_songs, true, preview)?;
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let artist = model::collection_name(response.name, "JioSaavn Artist")?;
        Ok(LoadOutcome::Playlist(Playlist::new(format!("{artist}'s Top Tracks"), tracks)))
    }

    async fn recommendations(&self, id: &str) -> Result<LoadOutcome, String> {
        let tracks = match self.station_recommendations(id).await {
            Ok(tracks) if !tracks.is_empty() => tracks,
            Ok(_) => self.artist_recommendations(id).await?,
            Err(err) => {
                tracing::debug!(%err, "jiosaavn station recommendations failed; trying artist fallback");
                self.artist_recommendations(id).await?
            }
        };
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        Ok(LoadOutcome::Playlist(Playlist::new("JioSaavn Recommendations", tracks)))
    }

    async fn station_recommendations(&self, id: &str) -> Result<Vec<Track>, String> {
        let entity = format!(r#"["{id}"]"#);
        let station: Value = self
            .api_get(
                "webradio.createEntityStation",
                &[
                    ("api_version", "4"),
                    ("ctx", "android"),
                    ("entity_id", entity.as_str()),
                    ("entity_type", "queue"),
                ],
            )
            .await?;
        let Some(station_id) = station.get("stationid").and_then(Value::as_str) else {
            return Ok(Vec::new());
        };
        let response: Value = self
            .api_get(
                "webradio.getSong",
                &[("api_version", "4"), ("ctx", "android"), ("stationid", station_id), ("k", "20")],
            )
            .await?;
        model::tracks_from_values(response, true)
    }

    async fn artist_recommendations(&self, id: &str) -> Result<Vec<Track>, String> {
        let seed: Value = self.api_get("song.getDetails", &[("pids", id)]).await?;
        let artist_ids = seed
            .get(id)
            .and_then(|track| track.get("primary_artists_id"))
            .and_then(Value::as_str)
            .ok_or_else(|| model::missing("recommendation artist ids"))?;
        let response: Value = self
            .api_get(
                "search.artistOtherTopSongs",
                &[
                    ("api_version", "4"),
                    ("ctx", "wap6dot0"),
                    ("artist_ids", artist_ids),
                    ("song_id", id),
                    ("language", "unknown"),
                ],
            )
            .await?;
        model::tracks_from_values(response, false)
    }

    async fn metadata(
        &self,
        id: &str,
        kind: &str,
        extra: &[(&str, &str)],
    ) -> Result<ApiResponse, String> {
        let mut parameters =
            vec![("api_version", "4"), ("ctx", "web6dot0"), ("token", id), ("type", kind)];
        parameters.extend_from_slice(extra);
        self.api_get("webapi.get", &parameters).await
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Route {
    kind: RouteKind,
    preview: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum RouteKind {
    Search(String),
    Recommendations(String),
    Song(String),
    Album(String),
    Playlist(String),
    Artist(String),
}

#[derive(Debug, Clone, Copy)]
enum Collection {
    Album,
    Playlist,
}

fn route(identifier: &str) -> Option<Route> {
    if let Some(inner) = identifier.strip_prefix(PREVIEW_PREFIX) {
        let mut parsed = route_inner(inner)?;
        parsed.preview = true;
        return Some(parsed);
    }
    route_inner(identifier)
}

fn route_inner(identifier: &str) -> Option<Route> {
    for prefix in [SEARCH_PREFIX, SOURCE_PREFIX] {
        if let Some(query) = identifier.strip_prefix(prefix).filter(|q| !q.is_empty()) {
            return Some(Route { kind: RouteKind::Search(query.to_owned()), preview: false });
        }
    }
    if let Some(id) = identifier.strip_prefix(RECOMMENDATIONS_PREFIX).filter(|id| !id.is_empty()) {
        return Some(Route { kind: RouteKind::Recommendations(id.to_owned()), preview: false });
    }
    let captures = ITEM_URL.as_ref()?.captures(identifier)?;
    let kind = captures.get(1)?.as_str();
    let id = captures.get(2)?.as_str().to_owned();
    let kind = match kind {
        "song" => RouteKind::Song(id),
        "album" => RouteKind::Album(id),
        "artist" => RouteKind::Artist(id),
        "featured" | "s/playlist" => RouteKind::Playlist(id),
        _ => return None,
    };
    Some(Route { kind, preview: false })
}

fn is_preview(track: &Track) -> Result<bool, String> {
    match track.plugin_info().get("isPreview") {
        None | Some(Value::Null) => Ok(false),
        Some(Value::Bool(value)) => Ok(*value),
        Some(_) => Err(String::from("JioSaavn track has a non-boolean isPreview field")),
    }
}

fn preview_url(track: &Track) -> Result<String, String> {
    track
        .plugin_info()
        .get("previewUrl")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| model::missing("preview URL"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_cover_prefixes_previews_and_urls() {
        assert_eq!(
            route("jssearch:apna bana"),
            Some(Route { kind: RouteKind::Search("apna bana".into()), preview: false })
        );
        assert_eq!(
            route("jiosaavn:apna bana"),
            Some(Route { kind: RouteKind::Search("apna bana".into()), preview: false })
        );
        assert_eq!(
            route("jsprev:jssearch:apna"),
            Some(Route { kind: RouteKind::Search("apna".into()), preview: true })
        );
        assert_eq!(
            route("jsrec:song-1"),
            Some(Route { kind: RouteKind::Recommendations("song-1".into()), preview: false })
        );
        assert_eq!(
            route("https://www.jiosaavn.com/song/apna-bana-le/ATIfejZ9bWw"),
            Some(Route { kind: RouteKind::Song("ATIfejZ9bWw".into()), preview: false })
        );
        assert_eq!(
            route("https://www.jiosaavn.com/album/bhediya/wSM2AOubajk?x=1"),
            Some(Route { kind: RouteKind::Album("wSM2AOubajk".into()), preview: false })
        );
        assert_eq!(
            route("https://www.jiosaavn.com/s/playlist/demo/list-id"),
            Some(Route { kind: RouteKind::Playlist("list-id".into()), preview: false })
        );
        assert_eq!(
            route("jsprev:https://www.jiosaavn.com/artist/demo/artist-id"),
            Some(Route { kind: RouteKind::Artist("artist-id".into()), preview: true })
        );
    }

    #[test]
    fn routes_reject_foreign_hosts_and_bad_ids() {
        assert!(route("https://example.test/song/apna/id").is_none());
        assert!(route("http://www.jiosaavn.com/song/apna/id").is_none());
        assert!(route("https://jiosaavn.com/song/apna/id").is_none());
        assert!(route("https://www.jiosaavn.com/song/apna/bad id").is_none());
        assert!(route("https://www.jiosaavn.com/unknown/apna/id").is_none());
        assert!(route("not a route").is_none());
    }
}
