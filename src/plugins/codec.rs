use std::sync::Arc;

use kairo_core::track::codec::{
    ExtendedTrackCodec, SourcePayloadCodec, SourceTrackCodec, TrackCodecError,
};
use kairo_core::track::{SourceData, TrackInfo};
use kairo_plugin_api::{MAX_DATA, MAX_MESSAGE};
use serde_json::{Map, Value};

const MAGIC: &[u8; 5] = b"KPLG\x01";
const NONE: u8 = 0;
const OPAQUE: u8 = 1;

pub(crate) struct PluginCodec {
    source: String,
}

impl PluginCodec {
    pub(crate) fn new(source: impl Into<String>) -> Self {
        Self { source: source.into() }
    }
}

impl SourceTrackCodec for PluginCodec {
    fn source_name(&self) -> &str {
        &self.source
    }
}

impl SourcePayloadCodec for PluginCodec {
    fn encode(
        &self,
        source_data: &SourceData,
        plugin_info: &Map<String, Value>,
    ) -> Result<Vec<u8>, TrackCodecError> {
        let info = serde_json::to_vec(plugin_info).map_err(|_| TrackCodecError::WrongSourceData)?;
        let info_len = u32::try_from(info.len()).map_err(|_| TrackCodecError::FieldTooLong)?;
        let (kind, data): (u8, &[u8]) = match source_data {
            SourceData::None => (NONE, &[]),
            SourceData::Opaque(data)
                if data.len() <= MAX_DATA && std::str::from_utf8(data).is_ok() =>
            {
                (OPAQUE, data)
            }
            _ => return Err(TrackCodecError::WrongSourceData),
        };
        if 4 + info.len() + data.len() > MAX_MESSAGE {
            return Err(TrackCodecError::FieldTooLong);
        }
        let mut payload = Vec::with_capacity(MAGIC.len() + 5 + info.len() + data.len());
        payload.extend_from_slice(MAGIC);
        payload.push(kind);
        payload.extend_from_slice(&info_len.to_be_bytes());
        payload.extend_from_slice(&info);
        payload.extend_from_slice(data);
        Ok(payload)
    }

    fn decode(
        &self,
        payload: &[u8],
        info: &TrackInfo,
    ) -> Result<(SourceData, Map<String, Value>), TrackCodecError> {
        let Some(payload) = payload.strip_prefix(MAGIC) else {
            return ExtendedTrackCodec.decode(payload, info);
        };
        let (&kind, payload) = payload.split_first().ok_or(TrackCodecError::Truncated)?;
        if payload.len() > MAX_MESSAGE {
            return Err(TrackCodecError::FieldTooLong);
        }
        let (length, payload) = payload.split_at_checked(4).ok_or(TrackCodecError::Truncated)?;
        let length =
            u32::from_be_bytes(length.try_into().map_err(|_| TrackCodecError::Truncated)?) as usize;
        let (info, data) = payload.split_at_checked(length).ok_or(TrackCodecError::Truncated)?;
        let plugin_info =
            serde_json::from_slice(info).map_err(|_| TrackCodecError::WrongSourceData)?;
        let source_data = match kind {
            NONE if data.is_empty() => SourceData::None,
            OPAQUE if data.len() <= MAX_DATA && std::str::from_utf8(data).is_ok() => {
                SourceData::Opaque(Arc::from(data))
            }
            _ => return Err(TrackCodecError::WrongSourceData),
        };
        Ok((source_data, plugin_info))
    }
}
