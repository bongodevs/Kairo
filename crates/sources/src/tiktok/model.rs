use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use serde_json::Value;

use crate::common::{ExtendedMeta, TrackSpec, build_track, id_str};

pub(crate) const SOURCE: &str = "tiktok";
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

pub(crate) fn extract_item_struct(html: &str) -> Result<Option<Value>, String> {
    const TAG: &str =
        "<script id=\"__UNIVERSAL_DATA_FOR_REHYDRATION__\" type=\"application/json\">";
    const END: &str = "</script>";
    let Some((_, tail)) = html.split_once(TAG) else {
        return Err(String::from(
            "TikTok web player data unavailable (region restriction or challenge page)",
        ));
    };
    let raw = tail
        .split_once(END)
        .map(|(body, _)| body)
        .ok_or_else(|| String::from("TikTok rehydration JSON truncated"))?;
    let root: Value = serde_json::from_str(raw).map_err(|e| format!("invalid TikTok JSON: {e}"))?;
    Ok(root
        .pointer("/__DEFAULT_SCOPE__/webapp.video-detail/itemInfo/itemStruct")
        .filter(|v| !v.is_null())
        .cloned())
}

pub(crate) fn parse_track(item: &Value, canonical_url: &str) -> Option<Track> {
    let id = id_str(item.get("id"))?;
    let title = item
        .get("desc")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let unique_id = item
        .pointer("/author/uniqueId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let author = item
        .pointer("/author/nickname")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or(unique_id)
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let duration_s = item.pointer("/video/duration").and_then(Value::as_u64).unwrap_or(0);
    let artwork_url = item
        .pointer("/video/cover")
        .or_else(|| item.pointer("/video/originCover"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let artist_url = unique_id.map(|u| format!("https://www.tiktok.com/@{u}"));
    let artist_artwork_url = item
        .pointer("/author/avatarLarger")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let uri = unique_id
        .map(|u| format!("https://www.tiktok.com/@{u}/video/{id}"))
        .unwrap_or_else(|| canonical_url.to_owned());

    Some(build_track(TrackSpec {
        id: uri.clone(),
        title,
        author,
        length_ms: duration_s.saturating_mul(1_000),
        uri: Some(uri),
        source_name: SOURCE,
        artwork_url,
        isrc: None,
        meta: ExtendedMeta { artist_url, artist_artwork_url, ..ExtendedMeta::default() },
    }))
}

pub(crate) fn extract_stream_url(item: &Value) -> Option<String> {
    if let Some(u) = item
        .pointer("/video/playAddr")
        .or_else(|| item.pointer("/video/downloadAddr"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        return Some(u.to_owned());
    }
    if let Some(list) = item.pointer("/video/bitrateInfo").and_then(Value::as_array) {
        for entry in list {
            if let Some(u) = entry
                .pointer("/PlayAddr/UrlList/0")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                return Some(u.to_owned());
            }
        }
    }
    item.pointer("/music/playUrl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}
