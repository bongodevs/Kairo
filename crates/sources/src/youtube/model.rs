use std::collections::BTreeMap;

use kairo_core::track::{Track, TrackBuilder, TrackInfo, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use kairo_core::{ExceptionSeverity, Millis, SourceReference};
use serde::Deserialize;

pub const SOURCE: &str = "youtube";
pub const DEFAULT_RESOLVER_URL: &str = "http://127.0.0.1:8787";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrackDto {
    pub identifier: String,
    pub title: String,
    pub author: String,
    pub length_ms: Option<u64>,
    pub is_stream: bool,
    pub is_seekable: bool,
    pub uri: String,
    pub artwork_url: Option<String>,
    pub isrc: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistDto {
    pub name: String,
    pub selected_track: Option<usize>,
    pub tracks: Vec<TrackDto>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ErrorDto {
    pub message: String,
    pub severity: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "loadType", rename_all = "camelCase")]
pub enum ResolveResponse {
    Track { data: TrackDto },
    Playlist { data: PlaylistDto },
    Search { data: Vec<TrackDto> },
    Empty,
    Error { data: ErrorDto },
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamResponse {
    pub url: String,
    pub format: StreamFormat,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum StreamFormat {
    Direct,
    Hls,
    Sabr,
}

#[must_use]
pub fn parse_severity(raw: Option<&str>) -> ExceptionSeverity {
    match raw {
        Some("suspicious") => ExceptionSeverity::Suspicious,
        Some("fault") => ExceptionSeverity::Fault,
        _ => ExceptionSeverity::Common,
    }
}

#[must_use]
pub fn to_track(dto: TrackDto) -> Track {
    let title = if dto.title.trim().is_empty() { String::from(UNKNOWN_TITLE) } else { dto.title };
    let author =
        if dto.author.trim().is_empty() { String::from(UNKNOWN_AUTHOR) } else { dto.author };
    let length = if dto.is_stream { None } else { dto.length_ms.map(Millis::new) };
    let info = TrackInfo {
        identifier: dto.identifier.clone(),
        is_seekable: dto.is_seekable,
        author,
        length,
        is_stream: dto.is_stream,
        title: title.clone(),
        uri: (!dto.uri.is_empty()).then_some(dto.uri),
        source_name: String::from(SOURCE),
        artwork_url: dto.artwork_url,
        isrc: dto.isrc,
    };
    TrackBuilder::new(SourceReference::with_title(dto.identifier, title), info).build()
}
