use std::sync::Mutex;

use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use songbird::input::Input;

use super::model::{self, BASE_URL, SOURCE};
use super::router::{self, RouteKind};
use crate::common::{clean_opt, load_error, now_ms, playlist_with_meta};
use crate::config::SourcesConfig;
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/133.0.0.0 Safari/537.36";
const TOKEN_TTL_MS: u64 = 12 * 3600 * 1000;

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct PandoraOptions {
    search_limit: usize,
    csrf_token: Option<String>,
}

impl Default for PandoraOptions {
    fn default() -> Self {
        Self { search_limit: 10, csrf_token: None }
    }
}

#[derive(Clone)]
struct PandoraTokens {
    auth_token: String,
    csrf_parsed: String,
    csrf_cookie: String,
    expires_at_ms: u64,
}

pub struct PandoraSource {
    client: crate::outbound::MediaClient,
    search_limit: usize,
    csrf_override: Option<String>,
    mirrors: Vec<String>,
    tokens: Mutex<Option<PandoraTokens>>,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<PandoraSource> {
    let (common, opts) = cfg.provider::<PandoraOptions>(SOURCE)?;
    tracing::info!("pandora source ready");
    Some(PandoraSource {
        client: ctx.http().clone(),
        search_limit: opts.search_limit.max(1),
        csrf_override: clean_opt(opts.csrf_token),
        mirrors: common.mirrors,
        tokens: Mutex::new(None),
    })
}

impl PandoraSource {
    async fn tokens(&self, force: bool) -> Result<PandoraTokens, String> {
        if !force {
            let guard = self.tokens.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(tok) = guard.as_ref()
                && now_ms() < tok.expires_at_ms
            {
                return Ok(tok.clone());
            }
        }

        let csrf_parsed = match &self.csrf_override {
            Some(v) => v.clone(),
            None => self.fetch_csrf_cookie().await.unwrap_or_else(|| format!("{:016x}", now_ms())),
        };
        let csrf_cookie = format!("csrftoken={csrf_parsed};Path=/;Domain=.pandora.com;Secure");

        let res = self
            .client
            .post(format!("{BASE_URL}/api/v1/auth/anonymousLogin"))
            .header("User-Agent", USER_AGENT)
            .header("Cookie", &csrf_cookie)
            .header("X-Csrftoken", &csrf_parsed)
            .header("Content-Type", "application/json")
            .body("")
            .send()
            .await
            .map_err(|e| format!("Pandora login failed: {e}"))?;

        if !res.status().is_success() {
            return Err(format!("Pandora login returned HTTP {}", res.status()));
        }
        let body: Value = res
            .json()
            .await
            .map_err(|e| format!("invalid Pandora login JSON: {}", e.without_url()))?;
        let auth_token = body
            .get("authToken")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("Pandora login missing authToken"))?
            .to_owned();

        let next = PandoraTokens {
            auth_token,
            csrf_parsed,
            csrf_cookie,
            expires_at_ms: now_ms() + TOKEN_TTL_MS,
        };
        *self.tokens.lock().unwrap_or_else(|e| e.into_inner()) = Some(next.clone());
        Ok(next)
    }

    async fn fetch_csrf_cookie(&self) -> Option<String> {
        let res = self.client.get(BASE_URL).header("User-Agent", USER_AGENT).send().await.ok()?;
        for hdr in res.headers().get_all(reqwest::header::SET_COOKIE) {
            let Ok(text) = hdr.to_str() else { continue };
            let first = text.split(';').next().unwrap_or("").trim();
            if let Some(val) = first.strip_prefix("csrftoken=")
                && !val.is_empty()
            {
                return Some(val.to_owned());
            }
        }
        None
    }

    async fn api_post(&self, path: &str, body: &Value) -> Result<Option<Value>, String> {
        let payload = serde_json::to_string(body).map_err(|e| e.to_string())?;
        for retry in [false, true] {
            let tok = self.tokens(retry).await?;
            let res = self
                .client
                .post(format!("{BASE_URL}{path}"))
                .header("User-Agent", USER_AGENT)
                .header("Accept", "application/json, text/plain, */*")
                .header("Content-Type", "application/json")
                .header("Origin", BASE_URL)
                .header("X-Csrftoken", &tok.csrf_parsed)
                .header("X-Authtoken", &tok.auth_token)
                .header("Cookie", &tok.csrf_cookie)
                .body(payload.clone())
                .send()
                .await
                .map_err(|e| format!("Pandora request failed: {e}"))?;
            let status = res.status();
            let val: Value = res
                .json()
                .await
                .map_err(|e| format!("invalid Pandora JSON for {path}: {}", e.without_url()))?;
            let err_code = val.get("errorCode").and_then(Value::as_i64);
            let err_str = val.get("errorString").and_then(Value::as_str).unwrap_or("");
            let is_err = !status.is_success() || err_code.is_some();
            if is_err
                && !retry
                && (err_code == Some(1001) || err_str.contains("could not be validated"))
            {
                continue;
            }
            if is_err {
                return Ok(None);
            }
            return Ok(Some(val));
        }
        Ok(None)
    }

    async fn annotate_missing(&self, annotations: &mut Map<String, Value>, ids: &[String]) {
        let missing: Vec<&String> =
            ids.iter().filter(|id| !annotations.contains_key(*id)).collect();
        if missing.is_empty() {
            return;
        }
        for chunk in missing.chunks(100) {
            if let Ok(Some(Value::Object(map))) = self
                .api_post("/api/v4/catalog/annotateObjects", &json!({ "pandoraIds": chunk }))
                .await
            {
                annotations.extend(map);
            }
        }
    }

    async fn search(&self, query: &str) -> Result<LoadOutcome, String> {
        let Some(data) = self
            .api_post(
                "/api/v3/sod/search",
                &json!({
                    "query": query,
                    "types": ["TR"],
                    "listener": null,
                    "start": 0,
                    "count": 100,
                    "annotate": true,
                    "annotationRecipe": "CLASS_OF_2019",
                }),
            )
            .await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(annotations) = data.get("annotations").and_then(Value::as_object) else {
            return Ok(LoadOutcome::Empty);
        };
        let results = data.get("results").and_then(Value::as_array).cloned().unwrap_or_default();
        let tracks: Vec<Track> = results
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|id| annotations.get(id))
            .filter(|node| node.get("type").and_then(Value::as_str) == Some("TR"))
            .filter_map(|node| model::map_track(node, annotations))
            .take(self.search_limit)
            .collect();
        Ok(if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) })
    }

    async fn track(&self, id: &str) -> Result<LoadOutcome, String> {
        let Some(data) =
            self.api_post("/api/v4/catalog/getDetails", &json!({ "pandoraId": id })).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(annotations) = data.get("annotations").and_then(Value::as_object) else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(node) = model::find_by_url_suffix(id, annotations) else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::map_track(node, annotations).map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn album(&self, id: &str) -> Result<LoadOutcome, String> {
        let Some(data) =
            self.api_post("/api/v4/catalog/getDetails", &json!({ "pandoraId": id })).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(annotations) = data.get("annotations").and_then(Value::as_object) else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(album_node) = model::find_by_url_suffix(id, annotations) else {
            return Ok(LoadOutcome::Empty);
        };
        let name =
            album_node.get("name").and_then(Value::as_str).unwrap_or("Unknown Album").to_owned();
        let author = album_node.get("artistName").and_then(Value::as_str).map(str::to_owned);
        let tracks: Vec<Track> = album_node
            .get("tracks")
            .and_then(Value::as_array)
            .map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .filter_map(|tid| annotations.get(tid))
                    .filter_map(|n| model::map_track(n, annotations))
                    .collect()
            })
            .unwrap_or_default();
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let total = album_node
            .get("trackCount")
            .and_then(Value::as_u64)
            .or_else(|| u64::try_from(tracks.len()).ok());
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "album",
            name,
            tracks,
            model::share_url(album_node, "album", id),
            model::artwork_url(Some(album_node)),
            author,
            total,
        )))
    }

    async fn artist(&self, id: &str, all_songs: bool) -> Result<LoadOutcome, String> {
        if all_songs {
            let Some(mut data) = self
                .api_post(
                    "/api/v4/catalog/getAllArtistTracksWithCollaborations",
                    &json!({ "artistPandoraId": id, "annotationLimit": 100 }),
                )
                .await?
            else {
                return Ok(LoadOutcome::Empty);
            };
            let ids: Vec<String> = data
                .get("tracks")
                .and_then(Value::as_array)
                .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_owned).collect())
                .unwrap_or_default();
            let mut annotations = data
                .get_mut("annotations")
                .and_then(Value::as_object_mut)
                .map(std::mem::take)
                .unwrap_or_default();
            self.annotate_missing(&mut annotations, &ids).await;
            let tracks: Vec<Track> = ids
                .iter()
                .filter_map(|tid| annotations.get(tid))
                .filter_map(|n| model::map_track(n, &annotations))
                .collect();
            if tracks.is_empty() {
                return Ok(LoadOutcome::Empty);
            }
            let total = u64::try_from(tracks.len()).ok();
            return Ok(LoadOutcome::Playlist(playlist_with_meta(
                "artist",
                String::from("All Songs"),
                tracks,
                format!("{BASE_URL}/artist/{id}"),
                None,
                None,
                total,
            )));
        }

        let Some(data) =
            self.api_post("/api/v4/catalog/getDetails", &json!({ "pandoraId": id })).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(annotations) = data.get("annotations").and_then(Value::as_object) else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(artist_node) = model::find_by_url_suffix(id, annotations) else {
            return Ok(LoadOutcome::Empty);
        };
        let name = artist_node.get("name").and_then(Value::as_str).unwrap_or("Artist").to_owned();
        let tracks: Vec<Track> = data
            .pointer("/artistDetails/topTracks")
            .and_then(Value::as_array)
            .map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .filter_map(|tid| annotations.get(tid))
                    .filter_map(|n| model::map_track(n, annotations))
                    .collect()
            })
            .unwrap_or_default();
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "artist",
            format!("{name}'s Top Tracks"),
            tracks,
            model::share_url(artist_node, "artist", id),
            model::artwork_url(Some(artist_node)),
            Some(name),
            total,
        )))
    }

    async fn playlist(&self, id: &str) -> Result<LoadOutcome, String> {
        let Some(mut data) = self
            .api_post(
                "/api/v7/playlists/getTracks",
                &json!({
                    "request": {
                        "pandoraId": id,
                        "playlistVersion": 0,
                        "offset": 0,
                        "limit": 5000,
                        "annotationLimit": 100,
                        "allowedTypes": ["TR"],
                        "bypassPrivacyRules": true,
                    }
                }),
            )
            .await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let ids: Vec<String> = data
            .get("tracks")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|t| t.get("pandoraId").and_then(Value::as_str))
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let mut annotations = data
            .get_mut("annotations")
            .and_then(Value::as_object_mut)
            .map(std::mem::take)
            .unwrap_or_default();
        self.annotate_missing(&mut annotations, &ids).await;
        let tracks: Vec<Track> = ids
            .iter()
            .filter_map(|tid| annotations.get(tid))
            .filter_map(|n| model::map_track(n, &annotations))
            .collect();
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let name = data.get("name").and_then(Value::as_str).unwrap_or("Playlist").to_owned();
        let author = data.get("listenerName").and_then(Value::as_str).map(str::to_owned);
        let total = data
            .get("totalTracks")
            .and_then(Value::as_u64)
            .or_else(|| u64::try_from(tracks.len()).ok());
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "playlist",
            name,
            tracks,
            model::share_url(&data, "playlist", id),
            model::artwork_url(Some(&data)),
            author,
            total,
        )))
    }

    async fn recommendations(&self, id: &str) -> Result<LoadOutcome, String> {
        let Some(data) =
            self.api_post("/api/v4/catalog/getDetails", &json!({ "pandoraId": id })).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let ids: Vec<String> = data
            .pointer("/trackDetails/similarTracks")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(Value::as_str).map(str::to_owned).collect())
            .unwrap_or_default();
        if ids.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let mut annotations = Map::new();
        self.annotate_missing(&mut annotations, &ids).await;
        let tracks: Vec<Track> = ids
            .iter()
            .filter_map(|tid| annotations.get(tid))
            .filter_map(|n| model::map_track(n, &annotations))
            .collect();
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "recommendations",
            String::from("Pandora Recommendations"),
            tracks,
            format!("{BASE_URL}/artist/track/{id}"),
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
            RouteKind::Album(id) => self.album(&id).await,
            RouteKind::Artist { id, all_songs } => self.artist(&id, all_songs).await,
            RouteKind::Playlist(id) => self.playlist(&id).await,
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

#[async_trait]
impl AudioSource for PandoraSource {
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
        Err(String::from("pandora tracks require mirror playback via SourceRegistry"))
    }
}
