use std::time::Duration;

use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::{Playlist, Track};
use reqwest::Url;
use serde::Deserialize;
use songbird::input::core::io::MediaSource;
use songbird::input::{AudioStream, AudioStreamError, Compose, HttpClient, HttpRequest, Input};

use super::model::{
    self, DEFAULT_RESOLVER_URL, ResolveResponse, StreamFormat, StreamResponse, parse_severity,
    to_track,
};
use super::router;
use crate::common::{clean_opt, load_error};
use crate::config::{SourceConfigError, SourcesConfig};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct YoutubeOptions {
    resolver_url: Option<String>,
    api_token: Option<String>,
    timeout_ms: u64,
    allow_search: bool,
    allow_direct_video_ids: bool,
    allow_direct_playlist_ids: bool,
}

impl Default for YoutubeOptions {
    fn default() -> Self {
        Self {
            resolver_url: None,
            api_token: None,
            timeout_ms: 30_000,
            allow_search: true,
            allow_direct_video_ids: true,
            allow_direct_playlist_ids: true,
        }
    }
}

pub struct YoutubeSource {
    transport: SourceContext,
    resolver_base: Url,
    api_token: Option<String>,
    request_timeout: Duration,
    allow_search: bool,
    allow_direct_video_ids: bool,
    allow_direct_playlist_ids: bool,
    playlist_limit: usize,
}

pub(crate) fn build(
    cfg: &SourcesConfig,
    ctx: &SourceContext,
) -> Result<Option<YoutubeSource>, SourceConfigError> {
    let Some((common, opts)) = cfg.provider::<YoutubeOptions>(model::SOURCE) else {
        return Ok(None);
    };

    let raw_url = clean_opt(opts.resolver_url)
        .or_else(|| clean_opt(std::env::var("KAIRO_YT_RESOLVER_URL").ok()))
        .unwrap_or_else(|| String::from(DEFAULT_RESOLVER_URL));

    let resolver_base = Url::parse(raw_url.trim())
        .map_err(|_| SourceConfigError::new(model::SOURCE, "resolverUrl is not a valid URL"))?;

    let api_token = clean_opt(opts.api_token)
        .or_else(|| clean_opt(std::env::var("KAIRO_YT_RESOLVER_TOKEN").ok()));

    let playlist_limit = common.playlist_load_limit.max(1).saturating_mul(100).min(1000);
    let request_timeout = Duration::from_millis(opts.timeout_ms.max(1_000));

    tracing::info!(resolver = %resolver_base.origin().ascii_serialization(), "youtube source ready");
    Ok(Some(YoutubeSource {
        transport: ctx.resolver(&resolver_base)?,
        resolver_base,
        api_token,
        request_timeout,
        allow_search: opts.allow_search,
        allow_direct_video_ids: opts.allow_direct_video_ids,
        allow_direct_playlist_ids: opts.allow_direct_playlist_ids,
        playlist_limit,
    }))
}

impl YoutubeSource {
    fn endpoint(&self, path: &str, query: &[(&str, &str)]) -> Result<Url, String> {
        let mut url = self
            .resolver_base
            .join(path)
            .map_err(|e| format!("invalid YouTube path {path}: {e}"))?;
        {
            let mut pairs = url.query_pairs_mut();
            for (k, v) in query {
                pairs.append_pair(k, v);
            }
        }
        Ok(url)
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, url: Url) -> Result<T, String> {
        let mut req = self.transport.http().get(url).timeout(self.request_timeout);
        if let Some(token) = &self.api_token {
            req = req.bearer_auth(token);
        }
        let res = req.send().await.map_err(|e| {
            tracing::warn!(%e, "youtube resolver unreachable");
            format!("YouTube resolver unreachable: {e}")
        })?;
        let status = res.status();
        if !status.is_success() {
            let body = res.text().await.unwrap_or_default();
            return Err(extract_error_message(status, &body));
        }
        res.json::<T>()
            .await
            .map_err(|e| format!("invalid YouTube resolver JSON: {}", e.without_url()))
    }

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let limit_str = self.playlist_limit.to_string();
        let url = match self.endpoint(
            "/v1/resolve",
            &[("identifier", identifier.trim()), ("playlistLimit", &limit_str)],
        ) {
            Ok(u) => u,
            Err(err) => return load_error(err, ExceptionSeverity::Fault),
        };

        let resolved: ResolveResponse = match self.get_json(url).await {
            Ok(r) => r,
            Err(err) => return load_error(err, ExceptionSeverity::Suspicious),
        };

        match resolved {
            ResolveResponse::Track { data } => LoadOutcome::Track(to_track(data)),
            ResolveResponse::Search { data } => {
                let tracks: Vec<Track> = data.into_iter().map(to_track).collect();
                if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) }
            }
            ResolveResponse::Playlist { data } => {
                let tracks: Vec<Track> = data.tracks.into_iter().map(to_track).collect();
                if tracks.is_empty() {
                    return LoadOutcome::Empty;
                }
                let playlist = match data.selected_track.filter(|&idx| idx < tracks.len()) {
                    Some(idx) => match Playlist::new(data.name, tracks).with_selected_track(idx) {
                        Ok(p) => p,
                        Err(_) => return LoadOutcome::Empty,
                    },
                    None => Playlist::new(data.name, tracks),
                };
                LoadOutcome::Playlist(playlist)
            }
            ResolveResponse::Empty => LoadOutcome::Empty,
            ResolveResponse::Error { data } => {
                load_error(data.message, parse_severity(data.severity.as_deref()))
            }
        }
    }
}

#[async_trait]
impl AudioSource for YoutubeSource {
    fn name(&self) -> &'static str {
        model::SOURCE
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(
            identifier,
            self.allow_search,
            self.allow_direct_video_ids,
            self.allow_direct_playlist_ids,
        )
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        self.resolve(identifier).await
    }

    async fn load_search(
        &self,
        query: &str,
        types: crate::search::SearchTypes,
        ctx: &SourceContext,
    ) -> Result<Option<crate::search::AudioSearchResult>, String> {
        use crate::search::{AudioSearchResult, SearchText, SearchType};

        let Some(term) = query.trim().strip_prefix("ytsearch:").map(str::trim) else {
            return Ok(None);
        };
        if term.is_empty() || !types.contains(SearchType::Text) {
            return Ok(None);
        }
        let url = format!(
            "https://suggestqueries-clients6.youtube.com/complete/search?client=youtube&q={}",
            crate::common::encode_uri_component(term)
        );
        let body = ctx
            .http()
            .get(&url)
            .timeout(self.request_timeout)
            .send()
            .await
            .map_err(|e| format!("YouTube autocomplete failed: {e}"))?
            .error_for_status()
            .map_err(|e| format!("YouTube autocomplete HTTP error: {}", e.without_url()))?
            .text()
            .await
            .map_err(|e| format!("YouTube autocomplete body error: {}", e.without_url()))?;
        let Some(texts) = parse_yt_suggestions(&body) else {
            return Ok(None);
        };
        Ok(Some(AudioSearchResult {
            texts: texts.into_iter().map(SearchText::new).collect(),
            ..AudioSearchResult::default()
        }))
    }

    async fn open(&self, track: &Track, _ctx: &SourceContext) -> Result<Input, String> {
        let ctx = &self.transport;
        let info = track.info().ok_or_else(|| String::from("unresolved YouTube track"))?;
        let url = self.endpoint("/v1/stream", &[("id", info.identifier.as_str())])?;
        let stream: StreamResponse = self.get_json(url).await?;

        let playback_url = self
            .resolver_base
            .join(&stream.url)
            .map_err(|e| format!("invalid YouTube playback URL: {e}"))?;

        let mut headers: Vec<(String, String)> = stream.headers.into_iter().collect();
        if playback_url.origin() == self.resolver_base.origin()
            && let Some(token) = &self.api_token
        {
            headers.push((String::from("Authorization"), format!("Bearer {token}")));
        }

        let input = match stream.format {
            StreamFormat::Direct => ctx.http_input_with_headers(playback_url.as_str(), headers),
            StreamFormat::Sabr => Input::Lazy(Box::new(SabrInput {
                base_url: playback_url,
                headers,
                sb_http: ctx.sb_http().clone(),
                is_stream: info.is_stream,
            })),
            StreamFormat::Hls => ctx.hls_input_with_headers(playback_url.as_str(), headers),
        };
        Ok(input)
    }
}

struct SabrInput {
    base_url: Url,
    headers: Vec<(String, String)>,
    sb_http: HttpClient,
    is_stream: bool,
}

impl SabrInput {
    async fn open_at(
        &self,
        start_ms: u64,
    ) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        let mut url = self.base_url.clone();
        if start_ms > 0 && !self.is_stream {
            url.query_pairs_mut().append_pair("startMs", &start_ms.to_string());
        }
        let mut req = HttpRequest::with_client_headers(
            &self.sb_http,
            url.to_string(),
            self.headers.iter().map(|(k, v)| (k.as_str(), v.as_str())),
        );
        req.create_async().await
    }
}

#[async_trait]
impl Compose for SabrInput {
    fn create(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        Err(AudioStreamError::Unsupported)
    }

    async fn create_async(
        &mut self,
    ) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        self.open_at(0).await
    }

    fn should_create_async(&self) -> bool {
        true
    }

    fn supports_time_recreate(&self) -> bool {
        !self.is_stream
    }

    async fn create_at_async(
        &mut self,
        seek_time: Duration,
    ) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        let ms = u64::try_from(seek_time.as_millis()).unwrap_or(u64::MAX);
        self.open_at(ms).await
    }
}

fn extract_error_message(status: reqwest::StatusCode, body: &str) -> String {
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(body)
        && let Some(msg) = json.get("message").and_then(serde_json::Value::as_str)
        && !msg.is_empty()
    {
        return format!("YouTube resolver HTTP {status}: {msg}");
    }
    format!("YouTube resolver returned HTTP {status}")
}

fn parse_yt_suggestions(jsonp: &str) -> Option<Vec<String>> {
    let start = jsonp.find('(')? + 1;
    let end = jsonp.rfind(')')?;
    let payload = jsonp.get(start..end)?;
    let parsed: serde_json::Value = serde_json::from_str(payload).ok()?;
    let items = parsed.get(1)?.as_array()?;
    let out: Vec<String> = items
        .iter()
        .filter_map(|entry| entry.get(0)?.as_str().map(str::to_owned))
        .filter(|s| !s.is_empty())
        .collect();
    (!out.is_empty()).then_some(out)
}

#[cfg(test)]
#[tokio::test]
async fn custom_private_resolver_is_scoped_to_youtube() {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://localhost:{}", listener.local_addr().unwrap().port());
    let ctx = SourceContext::new(Duration::from_secs(3), &Default::default()).unwrap();
    assert!(ctx.http().get(&url).send().await.is_err());
    let mut cfg = SourcesConfig::default();
    cfg.extra.insert("youtube".into(), serde_json::json!({"resolverUrl": url}));
    let source = build(&cfg, &ctx).unwrap().unwrap();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        let mut line = String::new();
        while socket.read_line(&mut line).await.unwrap() > 0 && line != "\r\n" {
            line.clear();
        }
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{\"loadType\":\"empty\"}")
            .await
            .unwrap();
    });
    assert!(matches!(source.resolve("ytsearch:test").await, LoadOutcome::Empty));
    server.await.unwrap();
}
