use kairo_core::track::{Track, UNKNOWN_AUTHOR};
use serde_json::{Map, Value};

use crate::common::{self, ExtendedMeta, TrackSpec, encode_uri_component};

pub(crate) const SOURCE: &str = "pandora";
pub(crate) const BASE_URL: &str = "https://www.pandora.com";

pub(crate) fn share_url(node: &Value, kind: &str, id: &str) -> String {
    node.get("shareableUrlPath")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map_or_else(|| format!("{BASE_URL}/{kind}/{id}"), |p| format!("{BASE_URL}{p}"))
}

pub(crate) fn artwork_url(node: Option<&Value>) -> Option<String> {
    let node = node?;
    if let Some(art_id) =
        node.pointer("/icon/artId").and_then(Value::as_str).filter(|s| !s.is_empty())
    {
        return Some(format!("https://content-images.p-cdn.com/{art_id}_1080W_1080H.jpg"));
    }
    let layers = node.get("thorLayers").and_then(Value::as_str).filter(|s| !s.is_empty())?;
    if let Some(grid) = layers.strip_prefix("_;grid") {
        return Some(format!(
            "https://dyn-images.p-cdn.com/?l=_;grid{}&w=1080&h=1080",
            encode_uri_component(grid)
        ));
    }
    Some(format!("https://content-images.p-cdn.com/{layers}_1080W_1080H.jpg"))
}

pub(crate) fn find_by_url_suffix<'a>(
    id: &str,
    annotations: &'a Map<String, Value>,
) -> Option<&'a Value> {
    let suffix = format!("/{id}");
    annotations.values().find(|val| {
        val.get("shareableUrlPath").and_then(Value::as_str).is_some_and(|p| p.ends_with(&suffix))
            || val.get("slugPlusPandoraId").and_then(Value::as_str).is_some_and(|s| s.ends_with(id))
    })
}

pub(crate) fn map_track(node: &Value, annotations: &Map<String, Value>) -> Option<Track> {
    let id = node.get("pandoraId").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let title = node.get("name").and_then(Value::as_str).filter(|s| !s.is_empty())?.to_owned();
    let duration_s = node.get("duration").and_then(Value::as_u64).unwrap_or(0);
    if duration_s == 0 {
        return None;
    }
    let author = node
        .get("artistName")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let uri = node
        .get("shareableUrlPath")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|p| format!("{BASE_URL}{p}"));
    let isrc =
        node.get("isrc").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    let album_node =
        node.get("albumId").and_then(Value::as_str).and_then(|aid| annotations.get(aid));
    let artist_node =
        node.get("artistId").and_then(Value::as_str).and_then(|aid| annotations.get(aid));

    Some(common::build_track(TrackSpec {
        id,
        title,
        author,
        length_ms: duration_s.saturating_mul(1_000),
        uri,
        source_name: SOURCE,
        artwork_url: artwork_url(Some(node)),
        isrc,
        meta: ExtendedMeta {
            album_name: album_node
                .and_then(|a| a.get("name"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            album_url: album_node
                .and_then(|a| a.get("shareableUrlPath"))
                .and_then(Value::as_str)
                .map(|p| format!("{BASE_URL}{p}")),
            artist_url: artist_node
                .and_then(|a| a.get("shareableUrlPath"))
                .and_then(Value::as_str)
                .map(|p| format!("{BASE_URL}{p}")),
            artist_artwork_url: artwork_url(artist_node),
            preview_url: None,
            is_preview: false,
        },
    }))
}
