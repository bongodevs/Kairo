use crate::common::decode_uri_component;

pub(crate) const TTS_PREFIX: &str = "ftts://";

pub(crate) struct TtsRequest {
    pub text: String,
    pub query: Vec<(String, String)>,
}

pub(crate) fn matches(identifier: &str) -> bool {
    identifier.trim_start().starts_with(TTS_PREFIX)
}

pub(crate) fn parse(identifier: &str) -> Option<TtsRequest> {
    let rest = identifier.trim().strip_prefix(TTS_PREFIX)?;
    let (raw_text, raw_query) = rest.split_once('?').unwrap_or((rest, ""));
    let text = decode_uri_component(raw_text.trim_end_matches('/')).trim().to_owned();
    if text.is_empty() {
        return None;
    }
    let query = raw_query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .filter_map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let key = decode_uri_component(k).trim().to_owned();
            (!key.is_empty()).then(|| (key, decode_uri_component(v)))
        })
        .collect();
    Some(TtsRequest { text, query })
}
