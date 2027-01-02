use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::{Playlist, Track};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use songbird::input::Input;

use super::model::{self, ApiResponse, MAX_TRACKS, MediaResponse};
use super::router::{self, RouteKind};
use crate::config::{SourceConfigError, SourcesConfig};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const DEFAULT_ENDPOINT: &str = "https://www.jiosaavn.com/api.php";

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct JioSaavnOptions {
    secret_key: Option<String>,
    endpoint: Option<String>,
}

impl JioSaavnOptions {
    fn resolve_and_validate(&mut self) -> Result<(), SourceConfigError> {
        if self.secret_key.is_none()
            && let Ok(env_key) = std::env::var("KAIRO_JIOSAAVN_SECRET_KEY")
            && !env_key.is_empty()
        {
            self.secret_key = Some(env_key);
        }
        if let Some(key) = &self.secret_key
            && key.len() != 8
        {
            return Err(SourceConfigError::new(
                model::SOURCE,
                "secretKey must contain exactly 8 UTF-8 bytes",
            ));
        }
        if let Some(endpoint) = &self.endpoint
            && (!(endpoint.starts_with("http://") || endpoint.starts_with("https://"))
                || endpoint.chars().any(char::is_whitespace))
        {
            return Err(SourceConfigError::new(
                model::SOURCE,
                "endpoint must be an http or https URL without whitespace",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy)]
enum Collection {
    Album,
    Playlist,
}

pub struct JioSaavnSource {
    client: crate::outbound::MediaClient,
    endpoint: String,
    secret_key: Option<[u8; 8]>,
    artist_top_tracks: usize,
}

pub(crate) fn build(
    cfg: &SourcesConfig,
    ctx: &SourceContext,
) -> Result<Option<JioSaavnSource>, SourceConfigError> {
    let Some((common, mut opts)) = cfg.provider::<JioSaavnOptions>(model::SOURCE) else {
        return Ok(None);
    };
    opts.resolve_and_validate()?;
    let secret_key = opts.secret_key.as_deref().and_then(|raw| raw.as_bytes().try_into().ok());
    tracing::info!("jiosaavn source ready");
    Ok(Some(JioSaavnSource {
        client: ctx.http().clone(),
        endpoint: opts.endpoint.unwrap_or_else(|| String::from(DEFAULT_ENDPOINT)),
        secret_key,
        artist_top_tracks: common.artist_load_limit.min(MAX_TRACKS),
    }))
}

impl JioSaavnSource {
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

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier) else {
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

    async fn open_url(&self, track: &Track) -> Result<String, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved JioSaavn track"))?;
        let preview = crate::mirror::preview_url(track)?;
        tracing::debug!(preview = preview.is_some(), "opening JioSaavn audio");
        if let Some(url) = preview {
            return Ok(url);
        }
        self.resolve_direct_url(&info.identifier).await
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
        response
            .json::<T>()
            .await
            .map_err(|err| format!("JioSaavn response decode failed: {}", err.without_url()))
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

#[async_trait]
impl AudioSource for JioSaavnSource {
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
        let url = self.open_url(track).await?;
        Ok(ctx.http_input(&url))
    }
}

#[cfg(test)]
#[tokio::test]
async fn full_track_with_preview_metadata_requires_direct_resolution() {
    let ctx = SourceContext::new(std::time::Duration::from_secs(1), &Default::default()).unwrap();
    let source = JioSaavnSource {
        client: ctx.http().clone(),
        endpoint: DEFAULT_ENDPOINT.into(),
        secret_key: None,
        artist_top_tracks: 1,
    };
    let preview = "https://preview.example/audio.mp4";
    for enabled in [false, true] {
        let item = model::ApiTrack {
            id: "fixture".into(),
            media_preview_url: Some(preview.into()),
            ..Default::default()
        };
        let track = model::build_track(item, false, enabled).unwrap();
        let result = source.open_url(&track).await;
        if enabled {
            assert_eq!(result.unwrap(), preview)
        } else {
            assert!(result.unwrap_err().contains("direct stream"))
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn api_get_decode_error_omits_url() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let _ = rustls_rustcrypto::provider().install_default();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let _ = socket.read(&mut [0; 1024]).await.unwrap();
        let body = b"not-json";
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        socket.write_all(resp.as_bytes()).await.unwrap();
        socket.write_all(body).await.unwrap();
    });
    let source = JioSaavnSource {
        client: crate::outbound::MediaClient::fixture_loopback(addr),
        endpoint: format!("http://{addr}/api.php"),
        secret_key: None,
        artist_top_tracks: 1,
    };
    let err = source
        .api_get::<serde_json::Value>("search.getResults", &[("q", "secret-marker")])
        .await
        .unwrap_err();
    assert!(err.contains("JioSaavn response decode failed"), "{err}");
    assert!(!err.contains("secret-marker") && !err.contains(&addr.to_string()), "{err}");
}
