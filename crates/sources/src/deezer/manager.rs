use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use reqwest::Url;
use serde::Deserialize;
use serde_json::{Value, json};
use songbird::input::Input;

use super::model::{self, SOURCE};
use super::router::{self, RecSeed, RouteKind};
use super::stream::DeezerInput;
use crate::common::{
    clean_opt, encode_uri_component, id_str, load_error, now_ms, parse_tracks, playlist_with_meta,
};
use crate::config::SourcesConfig;
use crate::keys_api::{KeyLease, KeysApiClient};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const PUBLIC_API_BASE: &str = "https://api.deezer.com/2.0";
const PRIVATE_API_BASE: &str = "https://www.deezer.com/ajax/gw-light.php";
const MEDIA_BASE: &str = "https://media.deezer.com/v1";
const SESSION_TTL_MS: u64 = 3600 * 1000;
const MASTER_KEY_SHA256: [u8; 32] = [
    52, 76, 41, 138, 120, 133, 48, 72, 198, 74, 16, 75, 82, 101, 186, 223, 15, 190, 111, 218, 176,
    71, 103, 11, 181, 136, 155, 247, 66, 203, 218, 240,
];

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct DeezerOptions {
    master_decryption_key: Option<String>,
    arl: Option<String>,
    arls: Vec<String>,
    formats: Vec<String>,
    mirror_fallback: bool,
}

impl Default for DeezerOptions {
    fn default() -> Self {
        Self {
            master_decryption_key: None,
            arl: None,
            arls: Vec::new(),
            formats: Vec::new(),
            mirror_fallback: true,
        }
    }
}

#[derive(Clone)]
struct CachedSession {
    api_token: String,
    cookie_header: String,
    expires_at_ms: u64,
}

pub struct DeezerSource {
    client: crate::outbound::MediaClient,
    no_redirect: crate::outbound::MediaClient,
    master_key: Option<Vec<u8>>,
    keys_api: Option<KeysApiClient>,
    arls: Vec<String>,
    arl_cursor: AtomicUsize,
    formats: Vec<String>,
    mirrors: Vec<String>,
    mirror_fallback: bool,
    session: Mutex<Option<CachedSession>>,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<DeezerSource> {
    let (common, opts) = cfg.provider::<DeezerOptions>(SOURCE)?;
    let mut arls: Vec<String> =
        opts.arls.into_iter().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
    if let Some(single) = clean_opt(opts.arl)
        && !arls.contains(&single)
    {
        arls.push(single);
    }

    let keys_api = KeysApiClient::from_sources_config(cfg, ctx.http().clone());

    let master_key =
        opts.master_decryption_key.map(|s| s.trim().as_bytes().to_vec()).filter(|b| !b.is_empty());
    if let Some(ref key) = master_key {
        use sha2::Digest;
        if <[u8; 32]>::from(sha2::Sha256::digest(key)) != MASTER_KEY_SHA256 {
            tracing::warn!("deezer masterDecryptionKey hash mismatch");
        }
    }

    let formats = if opts.formats.is_empty() {
        vec![String::from("MP3_128"), String::from("MP3_64")]
    } else {
        opts.formats
    };
    let no_redirect = ctx.no_redirect.clone();

    tracing::info!(
        arls = arls.len(),
        keys_api = keys_api.is_some(),
        has_key = master_key.is_some(),
        mirror_fallback = opts.mirror_fallback,
        "deezer source ready"
    );
    Some(DeezerSource {
        client: ctx.http().clone(),
        no_redirect,
        master_key,
        keys_api,
        arls,
        arl_cursor: AtomicUsize::new(0),
        formats,
        mirrors: common.mirrors,
        mirror_fallback: opts.mirror_fallback,
        session: Mutex::new(None),
    })
}

impl DeezerSource {
    fn has_direct_creds(&self) -> bool {
        self.master_key.is_some() && (self.keys_api.is_some() || !self.arls.is_empty())
    }

    fn next_inline_arl(&self) -> Option<&str> {
        if self.arls.is_empty() {
            return None;
        }
        let idx = self.arl_cursor.fetch_add(1, Ordering::Relaxed) % self.arls.len();
        Some(self.arls[idx].as_str())
    }

    async fn get_json(&self, path: &str) -> Result<Option<Value>, String> {
        let url = format!("{PUBLIC_API_BASE}{path}");
        let res = self
            .client
            .get(&url)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| format!("Deezer API request failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(format!("Deezer API returned HTTP {}", res.status()));
        }
        let val: Value =
            res.json().await.map_err(|e| format!("invalid Deezer JSON: {}", e.without_url()))?;
        if val.get("error").is_some_and(|e| !e.is_null()) {
            return Ok(None);
        }
        Ok(Some(val))
    }

    async fn anon_session(&self) -> Result<CachedSession, String> {
        {
            let guard = self.session.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(s) = guard.as_ref()
                && now_ms() < s.expires_at_ms
            {
                return Ok(s.clone());
            }
        }
        let url = format!(
            "{PRIVATE_API_BASE}?method=deezer.getUserData&input=3&api_version=1.0&api_token="
        );
        let res = self
            .client
            .post(&url)
            .header("Content-Type", "application/json")
            .body("")
            .send()
            .await
            .map_err(|e| format!("Deezer session request failed: {e}"))?;
        let mut sid = String::new();
        let mut uniq = String::new();
        for hdr in res.headers().get_all(reqwest::header::SET_COOKIE) {
            let Ok(text) = hdr.to_str() else { continue };
            let first = text.split(';').next().unwrap_or("").trim();
            if let Some(v) = first.strip_prefix("sid=") {
                sid = v.to_owned();
            } else if let Some(v) = first.strip_prefix("dzr_uniq_id=") {
                uniq = v.to_owned();
            }
        }
        let json: Value = res
            .json()
            .await
            .map_err(|e| format!("invalid Deezer session JSON: {}", e.without_url()))?;
        let api_token =
            json.pointer("/results/checkForm").and_then(Value::as_str).unwrap_or("").to_owned();
        if api_token.is_empty() {
            return Err(String::from("Deezer session missing api_token"));
        }
        let cached = CachedSession {
            api_token,
            cookie_header: format!("sid={sid}; dzr_uniq_id={uniq}"),
            expires_at_ms: now_ms() + SESSION_TTL_MS,
        };
        *self.session.lock().unwrap_or_else(|e| e.into_inner()) = Some(cached.clone());
        Ok(cached)
    }

    async fn resolve_share(&self, url: &str) -> Result<Option<String>, String> {
        let res = self
            .no_redirect
            .get(url)
            .send()
            .await
            .map_err(|e| format!("Deezer share link failed: {e}"))?;
        let Some(loc) = res.headers().get(reqwest::header::LOCATION).and_then(|v| v.to_str().ok())
        else {
            return Ok(None);
        };
        let parsed = Url::parse(loc).map_err(|e| format!("invalid Deezer redirect: {e}"))?;
        let dest = parsed
            .query_pairs()
            .find_map(|(k, v)| (k == "dest").then(|| v.into_owned()))
            .unwrap_or_else(|| loc.to_owned());
        let final_url = Url::parse(&dest).map_err(|e| format!("invalid Deezer dest URL: {e}"))?;
        if final_url.path().ends_with("/404") {
            return Ok(None);
        }
        Ok(Some(format!(
            "{}://{}{}",
            final_url.scheme(),
            final_url.host_str().unwrap_or("www.deezer.com"),
            final_url.path()
        )))
    }

    async fn search(&self, query: &str, preview: bool) -> Result<LoadOutcome, String> {
        let Some(data) =
            self.get_json(&format!("/search?q={}", encode_uri_component(query))).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks = parse_tracks(data.get("data"), |i| model::parse_track(i, preview, None));
        Ok(if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) })
    }

    pub(crate) async fn find_track_id(
        &self,
        title: &str,
        author: &str,
        isrc: Option<&str>,
    ) -> Option<String> {
        if let Some(code) = isrc.map(str::trim).filter(|s| !s.is_empty())
            && let Ok(LoadOutcome::Track(t)) = self.isrc(code, false).await
            && let Some(id) = t.info().map(|i| i.identifier.clone())
        {
            return Some(id);
        }
        let query = format!("{title} {author}");
        if let Ok(LoadOutcome::Search(list)) = self.search(query.trim(), false).await
            && let Some(first) = list.first()
            && let Some(id) = first.info().map(|i| i.identifier.clone())
        {
            return Some(id);
        }
        None
    }

    pub(crate) async fn get_lyrics(
        &self,
        id: &str,
    ) -> Result<Option<crate::lyrics::AudioLyrics>, String> {
        let session = self.anon_session().await?;
        let url = format!(
            "{PRIVATE_API_BASE}?method=song.getLyrics&input=3&api_version=1.0&api_token={}",
            session.api_token
        );
        let res = self
            .client
            .post(&url)
            .header("Cookie", &session.cookie_header)
            .header("Content-Type", "application/json")
            .json(&json!({ "sng_id": id }))
            .send()
            .await
            .map_err(|e| format!("Deezer lyrics request failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("Deezer lyrics returned HTTP {}", res.status()));
        }
        let val: Value = res
            .json()
            .await
            .map_err(|e| format!("invalid Deezer lyrics JSON: {}", e.without_url()))?;
        if val.get("error").is_some_and(|e| {
            e.as_array().is_some_and(|a| !a.is_empty())
                || e.as_object().is_some_and(|o| !o.is_empty())
        }) {
            return Ok(None);
        }
        let Some(results) = val.get("results").filter(|v| v.is_object()) else {
            return Ok(None);
        };
        let text = clean_opt(results.get("LYRICS_TEXT").and_then(Value::as_str).map(str::to_owned));
        let lines = results
            .get("LYRICS_SYNC_JSON")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let line = item.get("line").and_then(Value::as_str)?.to_owned();
                        let timestamp = item
                            .get("milliseconds")
                            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()))
                            .unwrap_or(0);
                        let duration = item
                            .get("duration")
                            .and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()));
                        Some(crate::lyrics::LyricsLine {
                            timestamp,
                            duration,
                            line,
                            plugin: serde_json::Map::new(),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .filter(|v| !v.is_empty());

        if text.is_none() && lines.is_none() {
            return Ok(None);
        }
        Ok(Some(crate::lyrics::AudioLyrics {
            source_name: String::from(SOURCE),
            provider: Some(String::from("LyricFind")),
            text,
            lines,
            plugin: serde_json::Map::new(),
        }))
    }

    async fn isrc(&self, code: &str, preview: bool) -> Result<LoadOutcome, String> {
        let Some(data) =
            self.get_json(&format!("/track/isrc:{}", encode_uri_component(code))).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::parse_track(&data, preview, None).map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn track(&self, id: &str, preview: bool) -> Result<LoadOutcome, String> {
        let Some(data) = self.get_json(&format!("/track/{id}")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::parse_track(&data, preview, None).map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn album(&self, id: &str, preview: bool) -> Result<LoadOutcome, String> {
        let Some(info) = self.get_json(&format!("/album/{id}")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(page) = self.get_json(&format!("/album/{id}/tracks?limit=10000")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let artist_art = info.pointer("/artist/picture_xl").and_then(Value::as_str);
        let tracks = parse_tracks(page.get("data"), |i| model::parse_track(i, preview, artist_art));
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let title = info.get("title").and_then(Value::as_str).unwrap_or("Deezer Album").to_owned();
        let uri = info
            .get("link")
            .and_then(Value::as_str)
            .map_or_else(|| format!("https://www.deezer.com/album/{id}"), str::to_owned);
        let artwork = info.get("cover_xl").and_then(Value::as_str).map(str::to_owned);
        let author = info
            .pointer("/contributors/0/name")
            .or_else(|| info.pointer("/artist/name"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let total = info.get("nb_tracks").and_then(Value::as_u64);
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "album", title, tracks, uri, artwork, author, total,
        )))
    }

    async fn playlist(&self, id: &str, preview: bool) -> Result<LoadOutcome, String> {
        let Some(info) = self.get_json(&format!("/playlist/{id}")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(page) = self.get_json(&format!("/playlist/{id}/tracks?limit=10000")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks = parse_tracks(page.get("data"), |i| model::parse_track(i, preview, None));
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let title =
            info.get("title").and_then(Value::as_str).unwrap_or("Deezer Playlist").to_owned();
        let uri = info
            .get("link")
            .and_then(Value::as_str)
            .map_or_else(|| format!("https://www.deezer.com/playlist/{id}"), str::to_owned);
        let artwork = info.get("picture_xl").and_then(Value::as_str).map(str::to_owned);
        let author = info.pointer("/creator/name").and_then(Value::as_str).map(str::to_owned);
        let total = info.get("nb_tracks").and_then(Value::as_u64);
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "playlist", title, tracks, uri, artwork, author, total,
        )))
    }

    async fn artist(&self, id: &str, preview: bool) -> Result<LoadOutcome, String> {
        let Some(info) = self.get_json(&format!("/artist/{id}")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let Some(page) = self.get_json(&format!("/artist/{id}/top?limit=50")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let artwork = info.get("picture_xl").and_then(Value::as_str).map(str::to_owned);
        let tracks =
            parse_tracks(page.get("data"), |i| model::parse_track(i, preview, artwork.as_deref()));
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let name = info.get("name").and_then(Value::as_str).unwrap_or("Unknown Artist").to_owned();
        let uri = info
            .get("link")
            .and_then(Value::as_str)
            .map_or_else(|| format!("https://www.deezer.com/artist/{id}"), str::to_owned);
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "artist",
            format!("{name}'s Top Tracks"),
            tracks,
            uri,
            artwork,
            Some(name),
            total,
        )))
    }

    async fn recommendations(&self, seed: RecSeed, preview: bool) -> Result<LoadOutcome, String> {
        let sess = self.anon_session().await?;
        let (method, body, uri) = match seed {
            RecSeed::Artist(aid) => (
                "song.getSmartRadio",
                json!({ "art_id": aid }),
                format!("https://www.deezer.com/artist/{aid}"),
            ),
            RecSeed::Track(tid) => (
                "song.getSearchTrackMix",
                json!({ "sng_id": tid, "start_with_input_track": "true" }),
                format!("https://deezer.com/track/{tid}"),
            ),
        };
        let url = format!(
            "{PRIVATE_API_BASE}?method={method}&input=3&api_version=1.0&api_token={}",
            sess.api_token
        );
        let res = self
            .client
            .post(&url)
            .header("Cookie", &sess.cookie_header)
            .header("Content-Type", "application/json")
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("Deezer recommendations failed: {e}"))?;
        let json: Value = res
            .json()
            .await
            .map_err(|e| format!("invalid Deezer rec JSON: {}", e.without_url()))?;
        let tracks: Vec<Track> = json
            .pointer("/results/data")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(|i| model::parse_rec_track(i, preview)).collect())
            .unwrap_or_default();
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "recommendations",
            String::from("Deezer Recommendations"),
            tracks,
            uri,
            None,
            None,
            total,
        )))
    }

    async fn resolve_playback(&self, track_id: &str) -> Result<DeezerInput, String> {
        let master_key = self.master_key.as_deref().ok_or_else(|| {
            String::from("Deezer playback requires masterDecryptionKey in config")
        })?;

        if let Some(keys_api) = &self.keys_api {
            let mut last_err = String::new();
            for retry in [false, true] {
                let lease: KeyLease = match keys_api.acquire("deezer", "arl", retry).await {
                    Ok(l) => l,
                    Err(e) => {
                        if let Some(inline) = self.next_inline_arl() {
                            return self
                                .resolve_playback_with_arl(track_id, inline, master_key)
                                .await;
                        }
                        return Err(e);
                    }
                };
                match self.resolve_playback_with_arl(track_id, &lease.secret, master_key).await {
                    Ok(input) => {
                        keys_api.record_success(&lease).await;
                        return Ok(input);
                    }
                    Err(err) if is_credential_error(&err) => {
                        keys_api.report_failure(&lease, "flagged", &err).await;
                        last_err = err;
                    }
                    Err(err) => {
                        keys_api.record_success(&lease).await;
                        return Err(err);
                    }
                }
            }
            return Err(last_err);
        }

        let arl = self
            .next_inline_arl()
            .ok_or_else(|| String::from("Deezer playback requires keysApi or arls in config"))?;
        self.resolve_playback_with_arl(track_id, arl, master_key).await
    }

    async fn resolve_playback_with_arl(
        &self,
        track_id: &str,
        arl: &str,
        master_key: &[u8],
    ) -> Result<DeezerInput, String> {
        let user_url = format!(
            "{PRIVATE_API_BASE}?method=deezer.getUserData&input=3&api_version=1.0&api_token="
        );
        let user_json: Value = self
            .client
            .get(&user_url)
            .header("Cookie", format!("arl={arl}"))
            .send()
            .await
            .map_err(|e| format!("Deezer auth request failed: {e}"))?
            .json()
            .await
            .map_err(|e| format!("invalid Deezer auth JSON: {}", e.without_url()))?;

        let api_token = user_json
            .pointer("/results/checkForm")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("Deezer ARL auth failed: missing checkForm"))?;
        let license_token = user_json
            .pointer("/results/USER/OPTIONS/license_token")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("Deezer ARL expired or missing license_token"))?;

        let song_url = format!(
            "{PRIVATE_API_BASE}?method=song.getData&input=3&api_version=1.0&api_token={api_token}"
        );
        let song_json: Value = self
            .client
            .post(&song_url)
            .header("Cookie", format!("arl={arl}"))
            .json(&json!({ "sng_id": track_id }))
            .send()
            .await
            .map_err(|e| format!("Deezer song.getData failed: {e}"))?
            .json()
            .await
            .map_err(|e| format!("invalid Deezer song JSON: {}", e.without_url()))?;

        let mut results = song_json.get("results").ok_or("Deezer missing song results")?;
        let empty_rights = results
            .get("RIGHTS")
            .is_none_or(|r| r.is_null() || r.as_object().is_some_and(|m| m.is_empty()));
        let mut effective_id = track_id.to_owned();
        if empty_rights
            && let Some(fb) = results.get("FALLBACK")
            && fb.get("TRACK_TOKEN").and_then(Value::as_str).is_some()
        {
            if let Some(fb_id) = id_str(fb.get("SNG_ID")) {
                effective_id = fb_id;
            }
            results = fb;
        }
        let track_token = results
            .get("TRACK_TOKEN")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("Deezer track missing TRACK_TOKEN"))?;

        let formats_json: Vec<Value> = self
            .formats
            .iter()
            .map(|fmt| json!({ "cipher": "BF_CBC_STRIPE", "format": fmt }))
            .collect();
        let media_json: Value = self
            .client
            .post(format!("{MEDIA_BASE}/get_url"))
            .json(&json!({
                "license_token": license_token,
                "media": [{ "type": "FULL", "formats": formats_json }],
                "track_tokens": [track_token],
            }))
            .send()
            .await
            .map_err(|e| format!("Deezer media/get_url failed: {e}"))?
            .json()
            .await
            .map_err(|e| format!("invalid Deezer media JSON: {}", e.without_url()))?;

        let media = media_json
            .pointer("/data/0/media/0")
            .filter(|m| !m.is_null())
            .ok_or_else(|| String::from("Deezer track is unavailable for this account/region"))?;
        let format_name = media.get("format").and_then(Value::as_str).unwrap_or("MP3_128");
        let stream_url = media
            .pointer("/sources/0/url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("Deezer media missing stream URL"))?
            .to_owned();
        let filesize_key = format!("FILESIZE_{format_name}");
        let content_length = results.get(&filesize_key).and_then(|v| match v {
            Value::Number(n) => n.as_u64(),
            Value::String(s) => s.parse().ok(),
            _ => None,
        });
        let key = model::derive_track_key(&effective_id, master_key)?;
        Ok(DeezerInput { client: self.client.clone(), url: stream_url, key, content_length })
    }

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier) else {
            return LoadOutcome::Empty;
        };
        let res = match route.kind {
            RouteKind::Share(url) => match self.resolve_share(&url).await {
                Ok(Some(resolved)) => {
                    let next = if route.preview { format!("dzprev:{resolved}") } else { resolved };
                    return Box::pin(self.resolve(&next)).await;
                }
                Ok(None) => Ok(LoadOutcome::Empty),
                Err(e) => Err(e),
            },
            RouteKind::Search(q) => self.search(&q, route.preview).await,
            RouteKind::Isrc(code) => self.isrc(&code, route.preview).await,
            RouteKind::Recommendations(seed) => self.recommendations(seed, route.preview).await,
            RouteKind::Track(id) => self.track(&id, route.preview).await,
            RouteKind::Album(id) => self.album(&id, route.preview).await,
            RouteKind::Playlist(id) => self.playlist(&id, route.preview).await,
            RouteKind::Artist(id) => self.artist(&id, route.preview).await,
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

fn is_credential_error(err: &str) -> bool {
    err.contains("license_token") || err.contains("checkForm") || err.contains("ARL")
}

#[async_trait]
impl AudioSource for DeezerSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn mirror_providers(&self) -> Option<&[String]> {
        (!self.has_direct_creds()).then_some(self.mirrors.as_slice())
    }

    fn fallback_mirrors(&self) -> Option<&[String]> {
        self.mirror_fallback.then_some(self.mirrors.as_slice())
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
        let Some(RouteKind::Search(term)) = router::route(query).map(|r| r.kind) else {
            return Ok(None);
        };
        let path = format!("/search/autocomplete?q={}", encode_uri_component(&term));
        let Some(data) = self.get_json(&path).await? else {
            return Ok(None);
        };
        Ok(Some(model::parse_search_result(&data, types)))
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        if let Some(url) = crate::mirror::preview_url(track)? {
            return Ok(ctx.http_input(&url));
        }
        let info = track.info().ok_or_else(|| String::from("unresolved Deezer track"))?;
        Ok(self.resolve_playback(&info.identifier).await?.into())
    }
}
