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
pub struct SourceContext {
    http: reqwest::Client,
    sb_http: HttpClient,
    timeout: Duration,
}

impl SourceContext {
    pub(crate) fn new(timeout: Duration) -> Self {
        let _ = rustls_rustcrypto::provider().install_default();
        let connect_timeout = timeout.max(Duration::from_secs(10));
        let read_timeout = timeout.max(Duration::from_secs(20));
        Self {
            http: reqwest::Client::builder()
                .connect_timeout(connect_timeout)
                .read_timeout(read_timeout)
                .build()
                .unwrap_or_default(),
            sb_http: HttpClient::with_timeout(timeout).unwrap_or_default(),
            timeout,
        }
    }

    #[must_use]
    pub fn http(&self) -> &reqwest::Client {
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
        LiveHlsInput::new(self.http.clone(), url.to_owned(), hdrs).into()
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
        VodHlsInput::new(self.http.clone(), url.to_owned(), hdrs).into()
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
    fn name(&self) -> &'static str;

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
