#![forbid(unsafe_code)]

pub mod config;
pub mod jiosaavn;
mod probe;

use std::path::Path;
use std::time::Duration;

use kairo_core::ExceptionSeverity;
use kairo_core::track::codec::TrackCodecs;
use kairo_core::track::{Playlist, Track};
use songbird::input::{File as SongbirdFile, HttpClient, HttpRequest, Input};

pub use self::config::{AudioSourcesConfig, JioSaavnConfig, SourceConfigError, SourcesConfig};
use self::jiosaavn::JioSaavnSource;
use self::jiosaavn::model::{JioSaavnCodec, SOURCE as JIOSAAVN_SOURCE};
use self::probe::probe_input;

#[derive(Debug)]
pub enum LoadOutcome {
    Track(Track),
    Playlist(Playlist),
    Search(Vec<Track>),
    Empty,
    Error { message: String, severity: ExceptionSeverity, cause: String },
}

pub struct SourceRegistry {
    http_enabled: bool,
    local_enabled: bool,
    jiosaavn: Option<JioSaavnSource>,
    sb_http: HttpClient,
}

impl SourceRegistry {
    pub fn new(
        enabled: &AudioSourcesConfig,
        sources_config: &SourcesConfig,
        timeout: Duration,
        codecs: &mut TrackCodecs,
    ) -> Result<Self, SourceConfigError> {
        sources_config.validate()?;
        let jiosaavn = enabled
            .jiosaavn
            .then(|| JioSaavnSource::from_config(&sources_config.jiosaavn, timeout))
            .flatten();
        if jiosaavn.is_some() {
            let _ = codecs.register(JioSaavnCodec);
        }
        let sb_http = HttpClient::with_timeout(timeout).unwrap_or_default();
        Ok(Self { http_enabled: enabled.http, local_enabled: enabled.local, jiosaavn, sb_http })
    }

    #[must_use]
    pub fn source_names(&self) -> Vec<String> {
        [
            (self.http_enabled, "http"),
            (self.local_enabled, "local"),
            (self.jiosaavn.is_some(), JIOSAAVN_SOURCE),
        ]
        .into_iter()
        .filter(|&(enabled, _)| enabled)
        .map(|(_, name)| String::from(name))
        .collect()
    }

    pub async fn load(&self, identifier: &str) -> LoadOutcome {
        if let Some(js) = &self.jiosaavn
            && JioSaavnSource::matches(identifier)
        {
            return js.load(identifier).await;
        }
        if self.http_enabled
            && (identifier.starts_with("http://") || identifier.starts_with("https://"))
        {
            return probe_input(self.http_input(identifier), "http", identifier, Some(identifier))
                .await;
        }
        if self.local_enabled {
            let path = identifier.strip_prefix("file://").unwrap_or(identifier);
            if Path::new(path).is_file() {
                return probe_input(
                    SongbirdFile::new(std::path::PathBuf::from(path)).into(),
                    "local",
                    path,
                    None,
                )
                .await;
            }
        }
        LoadOutcome::Empty
    }

    pub async fn open_input(&self, track: &Track) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("track is unresolved"))?;
        match info.source_name.as_str() {
            "http" if self.http_enabled => {
                Ok(self.http_input(info.uri.as_deref().unwrap_or(&info.identifier)))
            }
            "http" => Err(String::from("http source is disabled")),
            "local" if self.local_enabled => Ok(SongbirdFile::new(info.identifier.clone()).into()),
            "local" => Err(String::from("local source is disabled")),
            JIOSAAVN_SOURCE => {
                let js = self
                    .jiosaavn
                    .as_ref()
                    .ok_or_else(|| String::from("jiosaavn source is disabled"))?;
                let url = js.open_url(track).await?;
                Ok(self.http_input(&url))
            }
            source_name => Err(format!("unknown source: {source_name}")),
        }
    }

    fn http_input(&self, url: &str) -> Input {
        HttpRequest::with_client_headers(
            &self.sb_http,
            url.to_owned(),
            std::iter::empty::<(&str, &str)>(),
        )
        .into()
    }
}
