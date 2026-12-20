use serde::Serialize;
use serde_json::{Map, Value};

use kairo_core::track::codec::{self, DecodeTrack, TrackCodecError, TrackCodecs};
use kairo_core::track::{Track, TrackSnapshot};

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackResponse {
    pub(crate) encoded: String,
    pub(crate) info: TrackInfoResponse,
    pub(crate) plugin_info: Map<String, Value>,
    pub(crate) user_data: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrackInfoResponse {
    pub(crate) identifier: String,
    pub(crate) is_seekable: bool,
    pub(crate) author: String,
    pub(crate) length: i64,
    pub(crate) is_stream: bool,
    pub(crate) position: i64,
    pub(crate) title: String,
    pub(crate) uri: Option<String>,
    pub(crate) source_name: String,
    pub(crate) artwork_url: Option<String>,
    pub(crate) isrc: Option<String>,
}

pub(crate) fn encode_track(
    track: &Track,
    codecs: &TrackCodecs,
) -> Result<TrackResponse, TrackCodecError> {
    let snapshot = track.snapshot(track.initial_position());
    let encoded = codec::encode(&snapshot, codecs)?;
    to_response(&encoded, &snapshot)
}

pub(crate) fn encode_snapshot(
    track: &TrackSnapshot,
    codecs: &TrackCodecs,
) -> Result<TrackResponse, TrackCodecError> {
    let encoded = codec::encode(track, codecs)?;
    to_response(&encoded, track)
}

pub(crate) fn decode_track(encoded: &str, codecs: &TrackCodecs) -> Result<Track, TrackCodecError> {
    match codec::decode(encoded, codecs)? {
        DecodeTrack::Track(track) => Ok(track),
        DecodeTrack::UnsupportedVersion { .. } | _ => Err(TrackCodecError::Truncated),
    }
}

pub(crate) fn to_response(
    encoded: &str,
    track: &TrackSnapshot,
) -> Result<TrackResponse, TrackCodecError> {
    let info = track.info().ok_or(TrackCodecError::UnresolvedTrack)?;
    Ok(TrackResponse {
        encoded: encoded.to_owned(),
        info: TrackInfoResponse {
            identifier: info.identifier.clone(),
            is_seekable: info.is_seekable,
            author: info.author.clone(),
            length: info
                .length
                .map_or(i64::MAX, |length| i64::try_from(length.get()).unwrap_or(i64::MAX)),
            is_stream: info.is_stream,
            position: i64::try_from(track.position().get()).unwrap_or(i64::MAX),
            title: info.title.clone(),
            uri: info.uri.clone(),
            source_name: info.source_name.clone(),
            artwork_url: info.artwork_url.clone(),
            isrc: info.isrc.clone(),
        },
        plugin_info: track.plugin_info().clone(),
        user_data: track.user_data().clone(),
    })
}
