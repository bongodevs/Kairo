use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use hmac::{Hmac, Mac};
use kairo_core::ExceptionSeverity;
use kairo_core::track::{Track, UNKNOWN_AUTHOR};
use serde::Deserialize;
use serde_json::Value;
use sha1::Sha1;
use songbird::input::Input;

use super::model::{self, SOURCE};
use super::router::{self, RouteKind};
use crate::common::{
    clean_opt, encode_uri_component, load_error, now_ms, parse_tracks, playlist_with_meta,
};
use crate::config::SourcesConfig;
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const API_BASE: &str = "https://api.audiomack.com/v1";

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct AudiomackOptions {
    search_limit: usize,
    artist_limit: usize,
    consumer_key: Option<String>,
    consumer_secret: Option<String>,
}

impl Default for AudiomackOptions {
    fn default() -> Self {
        Self { search_limit: 20, artist_limit: 100, consumer_key: None, consumer_secret: None }
    }
}

pub struct AudiomackSource {
    client: crate::outbound::MediaClient,
    consumer_key: String,
    consumer_secret: String,
    search_limit: usize,
    artist_limit: usize,
    nonce_seq: AtomicU64,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<AudiomackSource> {
    let (_, opts) = cfg.provider::<AudiomackOptions>(SOURCE)?;
    let consumer_key = clean_opt(opts.consumer_key)
        .or_else(|| clean_opt(std::env::var("KAIRO_AUDIOMACK_CONSUMER_KEY").ok()));
    let consumer_secret = clean_opt(opts.consumer_secret)
        .or_else(|| clean_opt(std::env::var("KAIRO_AUDIOMACK_CONSUMER_SECRET").ok()));
    let (Some(consumer_key), Some(consumer_secret)) = (consumer_key, consumer_secret) else {
        tracing::info!("audiomack skipped: missing consumerKey/consumerSecret");
        return None;
    };
    tracing::info!("audiomack source ready");
    Some(AudiomackSource {
        client: ctx.http().clone(),
        consumer_key,
        consumer_secret,
        search_limit: opts.search_limit.clamp(1, 50),
        artist_limit: opts.artist_limit.clamp(1, 200),
        nonce_seq: AtomicU64::new(1),
    })
}

impl AudiomackSource {
    fn oauth_header(&self, method: &str, base_url: &str, query: &[(&str, &str)]) -> String {
        let ts =
            SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()).to_string();
        let seq = self.nonce_seq.fetch_add(1, Ordering::Relaxed);
        let nonce = format!("{}{seq}", now_ms());

        let mut oauth = vec![
            ("oauth_consumer_key", self.consumer_key.as_str()),
            ("oauth_nonce", nonce.as_str()),
            ("oauth_signature_method", "HMAC-SHA1"),
            ("oauth_timestamp", ts.as_str()),
            ("oauth_version", "1.0"),
        ];

        let mut all_params: Vec<(String, String)> = oauth
            .iter()
            .chain(query.iter())
            .map(|(k, v)| (encode_uri_component(k), encode_uri_component(v)))
            .collect();
        all_params.sort();

        let param_str =
            all_params.into_iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join("&");

        let base_string = format!(
            "{}&{}&{}",
            method.to_ascii_uppercase(),
            encode_uri_component(base_url),
            encode_uri_component(&param_str)
        );
        let signing_key = format!("{}&", encode_uri_component(&self.consumer_secret));

        let sig = match Hmac::<Sha1>::new_from_slice(signing_key.as_bytes()) {
            Ok(mut mac) => {
                mac.update(base_string.as_bytes());
                STANDARD.encode(mac.finalize().into_bytes())
            }
            Err(_) => String::new(),
        };

        oauth.push(("oauth_signature", sig.as_str()));
        let mut header = String::from("OAuth ");
        for (i, (k, v)) in oauth.iter().enumerate() {
            if i > 0 {
                header.push_str(", ");
            }
            let _ = write!(header, "{k}=\"{}\"", encode_uri_component(v));
        }
        header
    }

    async fn request_json(
        &self,
        method: reqwest::Method,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<Option<Value>, String> {
        let base_url = format!("{API_BASE}{path}");
        let auth = self.oauth_header(method.as_str(), &base_url, query);
        let url = if query.is_empty() {
            base_url
        } else {
            let qs = query
                .iter()
                .map(|(k, v)| format!("{}={}", encode_uri_component(k), encode_uri_component(v)))
                .collect::<Vec<_>>()
                .join("&");
            format!("{base_url}?{qs}")
        };
        let res = self
            .client
            .request(method, &url)
            .header("Authorization", auth)
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| format!("Audiomack API failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(format!("Audiomack API returned HTTP {}", res.status()));
        }
        res.json::<Value>()
            .await
            .map(Some)
            .map_err(|e| format!("invalid Audiomack JSON: {}", e.without_url()))
    }

    async fn search(&self, query: &str) -> Result<LoadOutcome, String> {
        let limit = self.search_limit.to_string();
        let Some(data) = self
            .request_json(
                reqwest::Method::GET,
                "/search",
                &[("q", query), ("show", "songs"), ("limit", &limit)],
            )
            .await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks = parse_tracks(data.get("results"), model::parse_track);
        Ok(if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) })
    }

    async fn song(&self, uploader: &str, slug: &str) -> Result<LoadOutcome, String> {
        let path = format!(
            "/music/song/{}/{}",
            encode_uri_component(uploader),
            encode_uri_component(slug)
        );
        let Some(data) = self.request_json(reqwest::Method::GET, &path, &[]).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let obj = data.get("results").unwrap_or(&data);
        Ok(model::parse_track(obj).map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn collection(
        &self,
        kind: &str,
        path: &str,
        fallback_url: &str,
    ) -> Result<LoadOutcome, String> {
        let Some(data) = self.request_json(reqwest::Method::GET, path, &[]).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let obj = data.get("results").unwrap_or(&data);
        let tracks = parse_tracks(obj.get("tracks"), model::parse_track);
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Audiomack")
            .to_owned();
        let author = obj
            .get("artist")
            .or_else(|| obj.pointer("/uploader/name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(UNKNOWN_AUTHOR)
            .to_owned();
        let artwork =
            model::image_url(obj.get("image")).or_else(|| model::image_url(obj.get("image_base")));
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            kind,
            title,
            tracks,
            fallback_url.to_owned(),
            artwork,
            Some(author),
            total,
        )))
    }

    async fn artist(&self, uploader: &str) -> Result<LoadOutcome, String> {
        let limit = self.artist_limit.to_string();
        let path = format!("/artist/{}/uploads", encode_uri_component(uploader));
        let Some(data) =
            self.request_json(reqwest::Method::GET, &path, &[("limit", &limit)]).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks = parse_tracks(data.get("results"), model::parse_track);
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let name = tracks
            .first()
            .and_then(Track::info)
            .map_or_else(|| uploader.to_owned(), |i| i.author.clone());
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "artist",
            format!("{name}'s Uploads"),
            tracks,
            format!("https://audiomack.com/{uploader}"),
            None,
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
            RouteKind::Song { uploader, slug } => self.song(&uploader, &slug).await,
            RouteKind::Album { uploader, slug } => {
                let path = format!(
                    "/music/album/{}/{}",
                    encode_uri_component(&uploader),
                    encode_uri_component(&slug)
                );
                self.collection(
                    "album",
                    &path,
                    &format!("https://audiomack.com/{uploader}/album/{slug}"),
                )
                .await
            }
            RouteKind::Playlist { uploader, slug } => {
                let path = format!(
                    "/playlist/{}/{}",
                    encode_uri_component(&uploader),
                    encode_uri_component(&slug)
                );
                self.collection(
                    "playlist",
                    &path,
                    &format!("https://audiomack.com/{uploader}/playlist/{slug}"),
                )
                .await
            }
            RouteKind::Artist(uploader) => self.artist(&uploader).await,
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

#[async_trait]
impl AudioSource for AudiomackSource {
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
        let info = track.info().ok_or_else(|| String::from("unresolved Audiomack track"))?;
        let id = encode_uri_component(&info.identifier);
        let data = match self
            .request_json(
                reqwest::Method::GET,
                &format!("/music/play/{id}"),
                &[("environment", "desktop-web"), ("hq", "true")],
            )
            .await
        {
            Ok(Some(v)) => v,
            _ => self
                .request_json(reqwest::Method::POST, &format!("/music/{id}/play"), &[])
                .await?
                .ok_or_else(|| String::from("Audiomack track play returned 404"))?,
        };
        let obj = data.get("results").unwrap_or(&data);
        let stream_url = data
            .as_str()
            .or_else(|| obj.as_str())
            .or_else(|| obj.get("streaming_url").and_then(Value::as_str))
            .or_else(|| obj.get("signedUrl").and_then(Value::as_str))
            .or_else(|| obj.get("url").and_then(Value::as_str))
            .or_else(|| data.get("signedUrl").and_then(Value::as_str))
            .or_else(|| data.get("url").and_then(Value::as_str))
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("Audiomack response missing streaming_url: {data}"))?;
        Ok(if stream_url.contains(".m3u8") {
            ctx.vod_hls_input(stream_url)
        } else {
            ctx.http_input(stream_url)
        })
    }
}
