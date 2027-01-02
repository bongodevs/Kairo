use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::{Playlist, Track};
use songbird::input::{File as SongbirdFile, HttpClient, HttpRequest, Input};

use crate::hls::{LiveHlsInput, VodHlsInput};
use crate::probe::probe_input;
use crate::search::{AudioSearchResult, SearchTypes};

#[derive(Debug)]
pub enum LoadOutcome {
    Track(Track),
    Playlist(Playlist),
    Search(Vec<Track>),
    Empty,
    Error { message: String, severity: ExceptionSeverity, cause: String },
}

/// Shared HTTP clients and probing helpers passed to every `AudioSource`.
#[derive(Clone)]
pub struct SourceContext {
    config: crate::outbound::MediaConfig,
    proxy: Option<reqwest::Url>,
    pub(crate) no_redirect: crate::outbound::MediaClient,
    http: crate::outbound::MediaClient,
    sb_http: HttpClient,
    timeout: Duration,
}

impl SourceContext {
    pub(crate) fn new(
        timeout: Duration,
        config: &crate::outbound::MediaConfig,
    ) -> Result<Self, crate::SourceConfigError> {
        Self::with_proxy(timeout, config, None)
    }

    pub(crate) fn with_proxy(
        timeout: Duration,
        config: &crate::outbound::MediaConfig,
        proxy: Option<reqwest::Url>,
    ) -> Result<Self, crate::SourceConfigError> {
        crate::outbound::context(timeout, config, proxy.as_ref()).map(
            |(http, no_redirect, sb_http)| Self {
                proxy,
                config: config.clone(),
                http,
                no_redirect,
                sb_http,
                timeout,
            },
        )
    }
    pub(crate) fn resolver(
        &self,
        default: &str,
        base: &reqwest::Url,
    ) -> Result<Self, crate::SourceConfigError> {
        if !base.as_str().starts_with(&format!("{default}/")) {
            return Ok(self.clone());
        }
        let mut config = self.config.clone();
        config
            .approved_origins
            .retain(|o| reqwest::Url::parse(&o.origin).is_ok_and(|u| u.origin() != base.origin()));
        config.approved_origins.push(crate::outbound::MediaOrigin {
            origin: default.to_owned(),
            addresses: vec!["127.0.0.1".to_owned().try_into().map_err(|_| {
                crate::SourceConfigError::new("youtube", "invalid loopback address")
            })?],
        });
        Self::with_proxy(self.timeout, &config, self.proxy.clone())
    }

    #[must_use]
    pub fn http(&self) -> &crate::outbound::MediaClient {
        &self.http
    }

    #[must_use]
    pub fn timeout(&self) -> Duration {
        self.timeout
    }

    #[must_use]
    pub(crate) fn sb_http(&self) -> &HttpClient {
        &self.sb_http
    }

    #[must_use]
    pub fn http_input(&self, url: &str) -> Input {
        self.http_input_with_headers(url, std::iter::empty::<(&str, &str)>())
    }

    #[must_use]
    pub fn hls_input(&self, url: &str) -> Input {
        self.hls_input_with_headers(url, std::iter::empty::<(&str, &str)>())
    }

    #[must_use]
    pub fn http_input_with_headers<I, K, V>(&self, url: &str, headers: I) -> Input
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        HttpRequest::with_client_headers(&self.sb_http, url.to_owned(), headers).into()
    }

    #[must_use]
    pub fn hls_input_with_headers<I, K, V>(&self, url: &str, headers: I) -> Input
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let hdrs = headers
            .into_iter()
            .map(|(k, v)| (k.as_ref().to_owned(), v.as_ref().to_owned()))
            .collect();
        LiveHlsInput::new(self.no_redirect.for_hls(), url.to_owned(), hdrs).into()
    }

    #[must_use]
    pub fn vod_hls_input(&self, url: &str) -> Input {
        self.vod_hls_input_with_headers(url, std::iter::empty::<(&str, &str)>())
    }

    #[must_use]
    pub fn vod_hls_input_with_headers<I, K, V>(&self, url: &str, headers: I) -> Input
    where
        I: IntoIterator<Item = (K, V)>,
        K: AsRef<str>,
        V: AsRef<str>,
    {
        let hdrs = headers
            .into_iter()
            .map(|(k, v)| (k.as_ref().to_owned(), v.as_ref().to_owned()))
            .collect();
        VodHlsInput::new(self.no_redirect.for_hls(), url.to_owned(), hdrs).into()
    }

    pub async fn probe_http(&self, url: &str, source_name: &str) -> LoadOutcome {
        probe_input(self.http_input(url), source_name, url, Some(url)).await
    }

    pub async fn probe_file(&self, path: &str, source_name: &str) -> LoadOutcome {
        probe_input(SongbirdFile::new(PathBuf::from(path)).into(), source_name, path, None).await
    }
}

/// Uniform interface implemented by each audio source backend.
#[async_trait]
pub trait AudioSource: Send + Sync {
    /// Canonical source name (`TrackInfo.source_name` and `[kairo.sources]`).
    fn name(&self) -> &str;

    fn direct_fallback(&self) -> bool {
        false
    }

    /// Mirror query templates when this source delegates playback to playable backends.
    fn mirror_providers(&self) -> Option<&[String]> {
        None
    }

    /// Optional fallback mirror templates tried if direct [`Self::open`] fails.
    fn fallback_mirrors(&self) -> Option<&[String]> {
        None
    }

    /// Populates missing metadata (such as ISRC) right before mirror lookup.
    async fn enrich_mirror_track(&self, _track: &mut Track, _ctx: &SourceContext) {}

    /// Fast pre-check before `load` runs network or disk I/O.
    fn can_handle(&self, identifier: &str) -> bool;

    /// Catch-all fallback sources (`local`, `http`) run only after specific providers decline.
    fn is_fallback(&self) -> bool {
        false
    }

    /// Resolves `identifier` into tracks, search results, or playlists.
    async fn load(&self, identifier: &str, ctx: &SourceContext) -> LoadOutcome;

    /// Resolves a structured search query into categorized results.
    async fn load_search(
        &self,
        _query: &str,
        _types: SearchTypes,
        _ctx: &SourceContext,
    ) -> Result<Option<AudioSearchResult>, String> {
        Ok(None)
    }

    /// Opens a playable Songbird input stream for a previously resolved track.
    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String>;
}

#[cfg(test)]
#[tokio::test]
async fn default_media_transport_blocks_unapproved_loopback() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        assert!(socket.read(&mut [0; 1024]).await.unwrap() > 0);
        socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
    });
    let ctx = SourceContext::new(Duration::from_secs(2), &Default::default()).unwrap();
    let url = format!("http://{addr}/");
    let error = ctx.http().get(&url).send().await.unwrap_err();
    assert!(error.to_string().contains("non-public media address"));
    use songbird::input::Compose;
    let mut playback =
        HttpRequest::with_client_headers(ctx.sb_http(), url.clone(), [("Accept", "audio/*")]);
    assert!(
        playback
            .create_async()
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("non-public media address")
    );
    let approved = crate::outbound::MediaClient::fixture_loopback(addr);
    assert!(approved.get(url).send().await.unwrap().status().is_success());
}
