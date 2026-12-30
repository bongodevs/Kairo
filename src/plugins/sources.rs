use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use kairo_core::track::codec::{SourcePayloadCodec, SourceTrackCodec, TrackCodecError};
use kairo_core::track::{Playlist, SourceData, Track, TrackBuilder, TrackInfo};
use kairo_core::{ExceptionSeverity, Millis, SourceReference};
use kairo_plugin_api::{
    LoadOutcomeDto, OpenStreamDto, PlaylistDto, ProbeRequest, SourceLoadRequest, SourceOpenRequest,
    SourceRegistration, TrackDto,
};
use regex::Regex;
use serde_json::{Map, Value};
use songbird::input::Input;

use kairo_sources::{AudioSource, LoadOutcome, SourceContext};

use super::NativeEntry;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PluginSourceKind {
    Source,
    Probe,
}

pub(crate) struct PluginSource {
    name: &'static str,
    entry: Arc<NativeEntry>,
    kind: PluginSourceKind,
    patterns: Vec<Regex>,
    fallback: bool,
}

pub(crate) fn build_plugin_source(
    entry: Arc<NativeEntry>,
    kind: PluginSourceKind,
    registration: &SourceRegistration,
) -> Result<PluginSource, String> {
    let name = registration.name.trim();
    if name.is_empty() {
        return Err(String::from("plugin source name must not be empty"));
    }
    let mut patterns = Vec::with_capacity(registration.patterns.len());
    for pattern in &registration.patterns {
        let compiled = Regex::new(pattern)
            .map_err(|err| format!("invalid source pattern {pattern:?}: {err}"))?;
        patterns.push(compiled);
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    Ok(PluginSource { name: leaked, entry, kind, patterns, fallback: registration.fallback })
}

impl PluginSource {
    fn matches(&self, identifier: &str) -> bool {
        if self.patterns.is_empty() {
            return self.fallback;
        }
        self.patterns.iter().any(|pattern| pattern.is_match(identifier))
    }

    fn open_stream(&self, ctx: &SourceContext, stream: &OpenStreamDto) -> Result<Input, String> {
        if let Some(local) = stream.local_path.as_deref().filter(|p| !p.trim().is_empty()) {
            return Ok(songbird::input::File::new(PathBuf::from(local)).into());
        }
        let Some(url) = stream.url.as_deref().filter(|u| !u.trim().is_empty()) else {
            return Err(String::from("plugin returned a stream without url or localPath"));
        };
        let headers: Vec<(String, String)> =
            stream.headers.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let input = match stream.hls {
            Some(kairo_plugin_api::HlsMode::Live) => ctx.hls_input_with_headers(url, headers),
            Some(kairo_plugin_api::HlsMode::Vod) => ctx.vod_hls_input_with_headers(url, headers),
            None => ctx.http_input_with_headers(url, headers),
        };
        Ok(input)
    }
}

#[async_trait]
impl AudioSource for PluginSource {
    fn name(&self) -> &'static str {
        self.name
    }

    fn can_handle(&self, identifier: &str) -> bool {
        self.matches(identifier)
    }

    fn is_fallback(&self) -> bool {
        self.fallback
    }

    async fn load(&self, identifier: &str, ctx: &SourceContext) -> LoadOutcome {
        match self.kind {
            PluginSourceKind::Source => {
                let request = SourceLoadRequest {
                    identifier: identifier.to_owned(),
                    source_name: self.name.to_owned(),
                };
                let result = self.entry.plugin.call_value(
                    "source.load",
                    serde_json::to_value(request).unwrap_or(Value::Null),
                );
                match result {
                    Ok(value) => match serde_json::from_value::<LoadOutcomeDto>(value) {
                        Ok(outcome) => outcome_from_dto(outcome, self.name),
                        Err(err) => LoadOutcome::Error {
                            message: format!("invalid plugin load outcome: {err}"),
                            severity: ExceptionSeverity::Fault,
                            cause: err.to_string(),
                        },
                    },
                    Err(err) => LoadOutcome::Error {
                        message: err.clone(),
                        severity: ExceptionSeverity::Common,
                        cause: err,
                    },
                }
            }
            PluginSourceKind::Probe => {
                let request = ProbeRequest {
                    source_name: self.name.to_owned(),
                    identifier: identifier.to_owned(),
                    uri: Some(identifier.to_owned()),
                };
                match self
                    .entry
                    .plugin
                    .call_value(
                        "container.probe",
                        serde_json::to_value(request).unwrap_or(Value::Null),
                    )
                    .and_then(|value| {
                        serde_json::from_value::<Option<OpenStreamDto>>(value)
                            .map_err(|err| err.to_string())
                    }) {
                    Ok(Some(stream)) => {
                        if let Some(url) = stream.url.as_deref().filter(|u| !u.trim().is_empty())
                            && stream.hls.is_none()
                        {
                            return ctx.probe_http(url, self.name).await;
                        }
                        if let Some(local) =
                            stream.local_path.as_deref().filter(|p| !p.trim().is_empty())
                        {
                            return ctx.probe_file(local, self.name).await;
                        }
                        LoadOutcome::Empty
                    }
                    Ok(None) => LoadOutcome::Empty,
                    Err(err) => {
                        tracing::warn!(plugin = %self.entry.plugin.name, source = self.name, %err, "container probe failed");
                        LoadOutcome::Empty
                    }
                }
            }
        }
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        match self.kind {
            PluginSourceKind::Source => {
                let request = SourceOpenRequest {
                    source_name: self.name.to_owned(),
                    identifier: track
                        .info()
                        .map(|info| info.identifier.clone())
                        .unwrap_or_default(),
                    track: track_to_dto(track, self.name),
                };
                let value = self.entry.plugin.call_value(
                    "source.open",
                    serde_json::to_value(request).unwrap_or(Value::Null),
                )?;
                let stream: OpenStreamDto =
                    serde_json::from_value(value).map_err(|err| err.to_string())?;
                self.open_stream(ctx, &stream)
            }
            PluginSourceKind::Probe => {
                let request = ProbeRequest {
                    source_name: self.name.to_owned(),
                    identifier: track
                        .info()
                        .map(|info| info.identifier.clone())
                        .unwrap_or_default(),
                    uri: track.info().and_then(|info| info.uri.clone()),
                };
                let value = self
                    .entry
                    .plugin
                    .call_value(
                        "container.probe",
                        serde_json::to_value(request).unwrap_or(Value::Null),
                    )
                    .map_err(|err| err.to_string())?;
                let stream: Option<OpenStreamDto> =
                    serde_json::from_value(value).map_err(|err| err.to_string())?;
                let stream = stream.ok_or_else(|| {
                    format!("container probe {} declined to open stream", self.name)
                })?;
                self.open_stream(ctx, &stream)
            }
        }
    }
}

fn outcome_from_dto(outcome: LoadOutcomeDto, source_name: &str) -> LoadOutcome {
    match outcome {
        LoadOutcomeDto::Track { track } => LoadOutcome::Track(track_from_dto(track, source_name)),
        LoadOutcomeDto::Playlist { playlist } => {
            LoadOutcome::Playlist(playlist_from_dto(playlist, source_name))
        }
        LoadOutcomeDto::Search { tracks } => LoadOutcome::Search(
            tracks.into_iter().map(|track| track_from_dto(track, source_name)).collect(),
        ),
        LoadOutcomeDto::Empty => LoadOutcome::Empty,
        LoadOutcomeDto::Error { message, severity, cause } => LoadOutcome::Error {
            message,
            severity: match severity.to_ascii_lowercase().as_str() {
                "suspicious" => ExceptionSeverity::Suspicious,
                "fault" => ExceptionSeverity::Fault,
                _ => ExceptionSeverity::Common,
            },
            cause,
        },
    }
}

pub(crate) fn track_from_dto(dto: TrackDto, default_source: &str) -> Track {
    let source_name =
        if dto.source_name.trim().is_empty() { default_source.to_owned() } else { dto.source_name };
    let source_data = match dto.source_data {
        Some(value) if !value.is_empty() => SourceData::Opaque(Arc::from(value.into_bytes())),
        _ => SourceData::None,
    };
    let title = if dto.title.is_empty() { String::from("Unknown title") } else { dto.title };
    let author = if dto.author.is_empty() { String::from("Unknown artist") } else { dto.author };
    let info = TrackInfo {
        identifier: dto.identifier.clone(),
        is_seekable: dto.is_seekable,
        author,
        length: dto.length.map(Millis::new),
        is_stream: dto.is_stream,
        title: title.clone(),
        uri: dto.uri,
        source_name,
        artwork_url: dto.artwork_url,
        isrc: dto.isrc,
    };
    TrackBuilder::new(SourceReference::with_title(dto.identifier, title), info)
        .source_data(source_data)
        .plugin_info(dto.plugin_info)
        .user_data(dto.user_data)
        .build()
}

pub(crate) fn playlist_from_dto(dto: PlaylistDto, source_name: &str) -> Playlist {
    let tracks: Vec<Track> =
        dto.tracks.into_iter().map(|track| track_from_dto(track, source_name)).collect();
    let mut playlist = Playlist::new(dto.name, tracks).with_plugin_info(dto.plugin_info);
    if dto.selected_track >= 0
        && let Ok(index) = usize::try_from(dto.selected_track)
    {
        let _ = playlist.set_selected_track(index);
    }
    playlist
}

pub(crate) fn track_to_dto(track: &Track, default_source: &str) -> TrackDto {
    let info = track.info();
    let source_data = match track.source_data() {
        SourceData::Opaque(bytes) if !bytes.is_empty() => {
            Some(String::from_utf8_lossy(bytes).into_owned())
        }
        _ => None,
    };
    TrackDto {
        identifier: info.map(|i| i.identifier.clone()).unwrap_or_default(),
        title: info.map(|i| i.title.clone()).unwrap_or_default(),
        author: info.map(|i| i.author.clone()).unwrap_or_default(),
        length: info.and_then(|i| i.length.map(Millis::get)),
        is_stream: info.is_some_and(|i| i.is_stream),
        is_seekable: info.is_some_and(|i| i.is_seekable),
        uri: info.and_then(|i| i.uri.clone()),
        artwork_url: info.and_then(|i| i.artwork_url.clone()),
        isrc: info.and_then(|i| i.isrc.clone()),
        source_name: info
            .map(|i| i.source_name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| default_source.to_owned()),
        plugin_info: track.plugin_info().clone(),
        user_data: track.user_data().clone(),
        source_data,
    }
}

/// Source payload codec for plugin sources, preserving pluginInfo and opaque source data.
pub(crate) struct PluginTrackCodec {
    name: String,
}

impl PluginTrackCodec {
    pub(crate) fn new(name: impl Into<String>) -> Self {
        Self { name: name.into() }
    }
}

impl SourceTrackCodec for PluginTrackCodec {
    fn source_name(&self) -> &str {
        &self.name
    }
}

impl SourcePayloadCodec for PluginTrackCodec {
    fn encode(
        &self,
        data: &SourceData,
        plugin_info: &Map<String, Value>,
    ) -> Result<Vec<u8>, TrackCodecError> {
        let source_data = match data {
            SourceData::Opaque(bytes) => Some(String::from_utf8_lossy(bytes).into_owned()),
            SourceData::None => None,
            SourceData::Probe { name, parameters } => {
                Some(format!("{name}|{}", parameters.as_deref().unwrap_or_default()))
            }
            _ => None,
        };
        serde_json::to_vec(&serde_json::json!({
            "sourceData": source_data,
            "pluginInfo": plugin_info,
        }))
        .map_err(|_| TrackCodecError::WrongSourceData)
    }

    fn decode(
        &self,
        payload: &[u8],
        _info: &TrackInfo,
    ) -> Result<(SourceData, Map<String, Value>), TrackCodecError> {
        let value: Value =
            serde_json::from_slice(payload).map_err(|_| TrackCodecError::WrongSourceData)?;
        let source_data = match value.get("sourceData").and_then(Value::as_str) {
            Some(text) if !text.is_empty() => SourceData::Opaque(Arc::from(text.as_bytes())),
            _ => SourceData::None,
        };
        let plugin_info =
            value.get("pluginInfo").and_then(Value::as_object).cloned().unwrap_or_default();
        Ok((source_data, plugin_info))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kairo_core::track::codec::{DecodeTrack, TrackCodecs, decode, encode};
    use kairo_core::track::{SourceData, TrackBuilder, TrackInfo};
    use kairo_core::{Millis, SourceReference};
    use serde_json::{Map, Value, json};

    use super::PluginTrackCodec;

    #[test]
    fn codec_roundtrips_plugin_info_and_source_data() {
        let mut codecs = TrackCodecs::new();
        codecs.register(PluginTrackCodec::new("demo")).expect("register");
        let mut plugin_info = Map::new();
        plugin_info.insert(String::from("demo"), json!({"flag": true}));
        let track = TrackBuilder::new(
            SourceReference::with_title("demo:1", "Title"),
            TrackInfo {
                identifier: String::from("demo:1"),
                is_seekable: true,
                author: String::from("Author"),
                length: Some(Millis::new(1000)),
                is_stream: false,
                title: String::from("Title"),
                uri: Some(String::from("demo:1")),
                artwork_url: None,
                isrc: None,
                source_name: String::from("demo"),
            },
        )
        .source_data(SourceData::Opaque(Arc::from("opaque".as_bytes())))
        .plugin_info(plugin_info)
        .build();
        let snapshot = track.snapshot(Millis::new(0));
        let encoded = encode(&snapshot, &codecs).expect("encode");
        match decode(&encoded, &codecs).expect("decode") {
            DecodeTrack::Track(decoded) => {
                assert_eq!(decoded.plugin_info().get("demo"), Some(&json!({"flag": true})));
                assert!(
                    matches!(decoded.source_data(), SourceData::Opaque(bytes) if bytes.as_ref() == b"opaque")
                );
            }
            other => panic!("unexpected decode {other:?}"),
        }
    }

    #[test]
    fn dto_roundtrip_preserves_playlist_selection() {
        use super::{playlist_from_dto, track_to_dto};
        use kairo_plugin_api::{PlaylistDto, TrackDto};
        let mut info = Map::new();
        info.insert(String::from("x"), Value::Bool(true));
        let track = TrackDto { identifier: String::from("id"), ..TrackDto::new("id", "T", "A") };
        let playlist = playlist_from_dto(
            PlaylistDto {
                name: String::from("p"),
                selected_track: 1,
                tracks: vec![
                    track.clone(),
                    TrackDto {
                        identifier: String::from("id2"),
                        ..TrackDto::new("id2", "T2", "A2")
                    },
                ],
                plugin_info: info,
            },
            "demo",
        );
        assert_eq!(playlist.selected_track_index(), Some(1));
        assert_eq!(playlist.plugin_info().get("x"), Some(&Value::Bool(true)));
        let dto = track_to_dto(&playlist.tracks()[0], "demo");
        assert_eq!(dto.identifier, "id");
    }
}
