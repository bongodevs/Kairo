use kairo_core::track::codec::{SourcePayloadCodec, SourceTrackCodec, TrackCodecError};
use kairo_core::track::{SourceData, TrackInfo};
use serde_json::{Map, Value};

use super::model::SOURCE;

const CODEC_MAGIC: &[u8; 4] = b"JSVN";

pub struct JioSaavnCodec;

impl SourceTrackCodec for JioSaavnCodec {
    fn source_name(&self) -> &str {
        SOURCE
    }
}

impl SourcePayloadCodec for JioSaavnCodec {
    fn encode(
        &self,
        data: &SourceData,
        plugin_info: &Map<String, Value>,
    ) -> Result<Vec<u8>, TrackCodecError> {
        if !matches!(data, SourceData::None) {
            return Err(TrackCodecError::WrongSourceData);
        }
        let info = serde_json::to_vec(plugin_info).map_err(|_| TrackCodecError::WrongSourceData)?;
        let mut out = Vec::with_capacity(CODEC_MAGIC.len() + info.len());
        out.extend_from_slice(CODEC_MAGIC);
        out.extend_from_slice(&info);
        Ok(out)
    }

    fn decode(
        &self,
        payload: &[u8],
        _info: &TrackInfo,
    ) -> Result<(SourceData, Map<String, Value>), TrackCodecError> {
        if payload.is_empty() {
            return Ok((SourceData::None, Map::new()));
        }
        let Some(rest) = payload.strip_prefix(CODEC_MAGIC) else {
            return Err(TrackCodecError::WrongSourceData);
        };
        let plugin_info =
            serde_json::from_slice(rest).map_err(|_| TrackCodecError::WrongSourceData)?;
        Ok((SourceData::None, plugin_info))
    }
}
