#![forbid(unsafe_code)]

pub mod config;
pub mod jiosaavn;

use std::path::Path;
use std::time::Duration;

use kairo_core::track::codec::TrackCodecs;
use kairo_core::track::{
    Playlist, SourceData, Track, TrackBuilder, TrackInfo, UNKNOWN_AUTHOR, UNKNOWN_TITLE,
};
use kairo_core::{ExceptionSeverity, Millis, SourceReference};
use songbird::input::codecs::{get_codec_registry, get_probe};
use songbird::input::{File as SongbirdFile, HttpClient, HttpRequest, Input, LiveInput};

pub use self::config::{
    AudioSourcesConfig, FallbackPlaceholder, FallbackProvider, JioSaavnConfig, SourceConfigError,
    SourcesConfig, resolve_providers,
};
use self::jiosaavn::model::JioSaavnCodec;
use self::jiosaavn::{JioSaavnOpen, JioSaavnSource};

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
    fallbacks: Vec<FallbackProvider>,
}

impl SourceRegistry {
    pub fn new(
        enabled: &AudioSourcesConfig,
        sources_config: &SourcesConfig,
        timeout: Duration,
        codecs: &mut TrackCodecs,
    ) -> Result<Self, SourceConfigError> {
        sources_config.validate()?;
        let jiosaavn = if enabled.jiosaavn {
            JioSaavnSource::from_config(&sources_config.jiosaavn, timeout)
        } else {
            None
        };
        if jiosaavn.is_some() {
            let _ = codecs.register(JioSaavnCodec);
        }

        let mut available_sources = Vec::new();
        if enabled.http {
            available_sources.push("http");
        }
        if enabled.local {
            available_sources.push("local");
        }
        if jiosaavn.is_some() {
            available_sources.push(jiosaavn::model::SOURCE);
        }

        let fallbacks = resolve_providers(&sources_config.providers, available_sources)?;
        let sb_http = HttpClient::with_timeout(timeout).unwrap_or_default();

        Ok(Self {
            http_enabled: enabled.http,
            local_enabled: enabled.local,
            jiosaavn,
            sb_http,
            fallbacks,
        })
    }

    #[must_use]
    pub fn source_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        if self.http_enabled {
            names.push(String::from("http"));
        }
        if self.local_enabled {
            names.push(String::from("local"));
        }
        if self.jiosaavn.is_some() {
            names.push(String::from(jiosaavn::model::SOURCE));
        }
        names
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
            return self.load_http(identifier).await;
        }

        if self.local_enabled {
            let path_str = identifier.strip_prefix("file://").unwrap_or(identifier);
            if Path::new(path_str).is_file() {
                return self.load_local(path_str).await;
            }
        }

        LoadOutcome::Empty
    }

    pub async fn open_input(&self, track: &Track) -> Result<Input, String> {
        self.open_track_input(track, true).await
    }

    fn open_track_input<'a>(
        &'a self,
        track: &'a Track,
        allow_mirror: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Input, String>> + Send + 'a>>
    {
        Box::pin(async move {
            let info = track.info().ok_or_else(|| String::from("track is unresolved"))?;
            match info.source_name.as_str() {
                "http" => Ok(self.http_input(info.uri.as_deref().unwrap_or(&info.identifier))),
                "local" => Ok(SongbirdFile::new(info.identifier.clone()).into()),
                jiosaavn::model::SOURCE => {
                    self.open_jiosaavn(track, &info.identifier, allow_mirror).await
                }
                source_name => Err(format!("unknown source: {source_name}")),
            }
        })
    }

    async fn open_jiosaavn(
        &self,
        track: &Track,
        identifier: &str,
        allow_mirror: bool,
    ) -> Result<Input, String> {
        let js =
            self.jiosaavn.as_ref().ok_or_else(|| String::from("jiosaavn source is disabled"))?;
        match js.resolve_open(track, allow_mirror) {
            Ok(JioSaavnOpen::Url(url)) => Ok(self.http_input(&url)),
            Ok(JioSaavnOpen::Mirror { title, author, isrc }) => {
                if let Some(mirrored) = self
                    .open_via_mirror(jiosaavn::model::SOURCE, &title, &author, isrc.as_deref())
                    .await
                {
                    return Ok(mirrored);
                }
                let url = js.resolve_direct_url(identifier).await?;
                Ok(self.http_input(&url))
            }
            Err(_) => {
                let url = js.resolve_direct_url(identifier).await?;
                Ok(self.http_input(&url))
            }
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

    async fn open_via_mirror(
        &self,
        outer_source: &str,
        title: &str,
        author: &str,
        isrc: Option<&str>,
    ) -> Option<Input> {
        let query = format!("{title} {author}").trim().to_owned();
        for provider in &self.fallbacks {
            if provider.source == outer_source {
                continue;
            }
            let identifier = match provider.placeholder {
                FallbackPlaceholder::Isrc => {
                    let code = isrc.map(|s| s.replace('-', ""))?;
                    provider.template.replace("%ISRC%", &code)
                }
                FallbackPlaceholder::Query => provider.template.replace("%QUERY%", &query),
            };
            let candidate = match self.load(&identifier).await {
                LoadOutcome::Track(t) => Some(t),
                LoadOutcome::Search(mut list) => (!list.is_empty()).then(|| list.remove(0)),
                LoadOutcome::Playlist(playlist) => playlist.tracks().first().map(Track::make_clone),
                LoadOutcome::Empty | LoadOutcome::Error { .. } => None,
            };
            if let Some(track) = candidate
                && let Some(info) = track.info()
                && info.source_name != outer_source
                && let Ok(input) = self.open_track_input(&track, false).await
            {
                return Some(input);
            }
        }
        None
    }

    async fn load_http(&self, url: &str) -> LoadOutcome {
        probe_songbird_input(self.http_input(url), "http", url, Some(url)).await
    }

    async fn load_local(&self, path: &str) -> LoadOutcome {
        let file = SongbirdFile::new(path.to_owned());
        probe_songbird_input(Input::from(file), "local", path, None).await
    }
}

async fn probe_songbird_input(
    input: Input,
    source_name: &str,
    identifier: &str,
    uri: Option<&str>,
) -> LoadOutcome {
    match input.make_playable_async(get_codec_registry(), get_probe()).await {
        Ok(mut playable) => {
            let mut title = String::from(UNKNOWN_TITLE);
            let mut author = String::from(UNKNOWN_AUTHOR);
            let mut length = None;
            let mut is_seekable = false;

            if let Input::Live(LiveInput::Parsed(ref mut parsed), _) = playable {
                if let Some(track) = parsed.format.default_track()
                    && let (Some(tb), Some(frames)) =
                        (track.codec_params.time_base, track.codec_params.n_frames)
                {
                    let t = tb.calc_time(frames);
                    let ms =
                        t.seconds.saturating_mul(1_000).saturating_add((t.frac * 1_000.0) as u64);
                    length = Some(Millis::new(ms));
                }
                if let Some(rev) = parsed.meta.get().and_then(|p| p.current().cloned()) {
                    for tag in rev.tags() {
                        match tag.std_key {
                            Some(songbird::input::core::meta::StandardTagKey::TrackTitle) => {
                                title = tag.value.to_string();
                            }
                            Some(songbird::input::core::meta::StandardTagKey::Artist) => {
                                author = tag.value.to_string();
                            }
                            _ => {}
                        }
                    }
                }
                is_seekable = length.is_some();
            }

            let info = TrackInfo {
                identifier: identifier.to_owned(),
                is_seekable,
                author,
                length,
                is_stream: length.is_none(),
                title: title.clone(),
                uri: uri.map(str::to_owned),
                source_name: source_name.to_owned(),
                artwork_url: None,
                isrc: None,
            };
            LoadOutcome::Track(
                TrackBuilder::new(SourceReference::with_title(identifier, title), info)
                    .source_data(SourceData::Probe {
                        name: probe_name(identifier),
                        parameters: None,
                    })
                    .build(),
            )
        }
        Err(err) => LoadOutcome::Error {
            message: err.to_string(),
            severity: ExceptionSeverity::Common,
            cause: err.to_string(),
        },
    }
}

fn probe_name(identifier: &str) -> String {
    let clean = identifier.split(['?', '#']).next().unwrap_or(identifier);
    Path::new(clean)
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| !ext.is_empty() && ext.len() <= 16)
        .map_or_else(|| String::from("unknown"), str::to_ascii_lowercase)
}
