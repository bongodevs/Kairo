use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use serde_json::Value;

use crate::common::{ExtendedMeta, TrackSpec, build_track, id_str};

pub(crate) const SOURCE: &str = "bilibili";
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

pub(crate) fn parse_track(data: &Value, page: Option<usize>) -> Result<Option<Track>, String> {
    let videos = data.get("videos").and_then(Value::as_u64).unwrap_or(1);
    if videos > 1 && page.is_none() {
        return Err(String::from(
            "Bilibili multipart videos are unsupported without an explicit page (?p=N)",
        ));
    }
    let bvid = data.get("bvid").and_then(Value::as_str).filter(|s| !s.is_empty());
    let aid = id_str(data.get("aid"));
    let Some(base_id) = bvid.map(str::to_owned).or(aid) else {
        return Ok(None);
    };

    let page_num = page.unwrap_or(1).max(1);
    let page_entry = data.get("pages").and_then(Value::as_array).and_then(|pages| {
        pages
            .iter()
            .find(|p| p.get("page").and_then(Value::as_u64) == Some(page_num as u64))
            .or_else(|| pages.first())
    });

    let cid = page_entry.and_then(|p| id_str(p.get("cid"))).or_else(|| id_str(data.get("cid")));
    let Some(cid_str) = cid else {
        return Ok(None);
    };

    let title = data
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = data
        .pointer("/owner/name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let duration_s = page_entry
        .and_then(|p| p.get("duration").and_then(Value::as_u64))
        .or_else(|| data.get("duration").and_then(Value::as_u64))
        .unwrap_or(0);
    let artwork_url = data.get("pic").and_then(Value::as_str).filter(|s| !s.is_empty()).map(|u| {
        if u.starts_with("http://") { u.replacen("http://", "https://", 1) } else { u.to_owned() }
    });
    let uri = if page.is_some() {
        Some(format!("https://www.bilibili.com/video/{base_id}?p={page_num}"))
    } else {
        Some(format!("https://www.bilibili.com/video/{base_id}"))
    };
    let artist_url =
        id_str(data.pointer("/owner/mid")).map(|mid| format!("https://space.bilibili.com/{mid}"));
    let artist_artwork_url = data
        .pointer("/owner/face")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    Ok(Some(build_track(TrackSpec {
        id: format!("{base_id}:{cid_str}"),
        title,
        author,
        length_ms: duration_s.saturating_mul(1_000),
        uri,
        source_name: SOURCE,
        artwork_url,
        isrc: None,
        meta: ExtendedMeta { artist_url, artist_artwork_url, ..ExtendedMeta::default() },
    })))
}

pub(crate) fn extract_stream_url(data: &Value) -> Option<String> {
    if let Some(audios) = data.pointer("/dash/audio").and_then(Value::as_array) {
        for item in audios {
            if let Some(u) = item
                .get("baseUrl")
                .or_else(|| item.get("base_url"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                return Some(u.to_owned());
            }
        }
    }
    data.pointer("/durl/0/url").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
}
