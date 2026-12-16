use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::codec::TrackCodecs;
use kairo_core::track::{Playlist, Track};
use songbird::input::{File as SongbirdFile, HttpClient, HttpRequest, Input};

use crate::config::SourcesConfig;
use crate::probe::probe_input;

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
        let _ = rustls::crypto::ring::default_provider().install_default();
        Self {
            http: reqwest::Client::builder().timeout(timeout).build().unwrap_or_default(),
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
    pub fn http_input(&self, url: &str) -> Input {
        HttpRequest::with_client_headers(
            &self.sb_http,
            url.to_owned(),
            std::iter::empty::<(&str, &str)>(),
        )
        .into()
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
    /// Canonical source name (`TrackInfo.source_name` and `[lavalink.server.sources]`).
    fn name(&self) -> &'static str;

    /// Catch-all sources (generic HTTP/local) run only after specialized providers decline.
    fn is_catch_all(&self) -> bool {
        false
    }

    /// Registers custom binary track payload codecs when this source is active.
    fn register_codec(&self, _codecs: &mut TrackCodecs) {}

    /// Fast pre-check before `load` runs network or disk I/O.
    fn can_handle(&self, identifier: &str) -> bool;

    /// Resolves `identifier` into tracks, search results, or playlists.
    async fn load(&self, identifier: &str, ctx: &SourceContext) -> LoadOutcome;

    /// Opens a playable Songbird input stream for a previously resolved track.
    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String>;
}

pub(crate) type SourceBuilder = fn(&SourcesConfig, &SourceContext) -> Option<Box<dyn AudioSource>>;
