use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use md5::{Digest, Md5};
use serde_json::Value;

use crate::common::{self, ExtendedMeta, TrackSpec, id_str, parse_tracks};
use crate::search::{AudioSearchResult, SearchType, SearchTypes, collection_stub};

pub(crate) const SOURCE: &str = "deezer";
pub(crate) const PREVIEW_LENGTH_MS: u64 = 30_000;

pub(crate) fn cover_from_md5(val: Option<&Value>) -> Option<String> {
    let md5 = val?.as_str()?.trim();
    if md5.is_empty() {
        return None;
    }
    Some(format!("https://cdn-images.dzcdn.net/images/cover/{md5}/1000x1000-000000-80-0-0.jpg"))
}

pub(crate) fn derive_track_key(track_id: &str, master_key: &[u8]) -> Result<[u8; 16], String> {
    if master_key.len() < 16 {
        return Err(String::from("Deezer masterDecryptionKey must be at least 16 bytes"));
    }
    let digest = Md5::digest(track_id.as_bytes());
    let hex_str = hex::encode(digest);
    let md5_bytes = hex_str.as_bytes();
    let mut out = [0u8; 16];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = md5_bytes[i] ^ md5_bytes[i + 16] ^ master_key[i];
    }
    Ok(out)
}

pub(crate) fn parse_track(
    item: &Value,
    preview: bool,
    fallback_artist_art: Option<&str>,
) -> Option<Track> {
    if let Some(kind) = item.get("type").and_then(Value::as_str)
        && kind != "track"
    {
        return None;
    }
    let id = id_str(item.get("id"))?;
    let title = item
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = item
        .pointer("/artist/name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let duration_s = item.get("duration").and_then(Value::as_u64).unwrap_or(0);
    let length_ms = if preview { PREVIEW_LENGTH_MS } else { duration_s.saturating_mul(1_000) };

    let artwork = item
        .pointer("/album/cover_xl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| cover_from_md5(item.get("md5_image")));
    let album_name = item
        .pointer("/album/title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let album_url =
        id_str(item.pointer("/album/id")).map(|aid| format!("https://www.deezer.com/album/{aid}"));
    let artist_url = id_str(item.pointer("/artist/id"))
        .map(|aid| format!("https://www.deezer.com/artist/{aid}"));
    let artist_artwork_url = item
        .pointer("/artist/picture_xl")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| fallback_artist_art.map(str::to_owned));
    let preview_url =
        item.get("preview").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);
    let isrc =
        item.get("isrc").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned);

    Some(common::build_track(TrackSpec {
        id: id.clone(),
        title,
        author,
        length_ms,
        uri: Some(format!("https://deezer.com/track/{id}")),
        source_name: SOURCE,
        artwork_url: artwork,
        isrc,
        meta: ExtendedMeta {
            album_name,
            album_url,
            artist_url,
            artist_artwork_url,
            preview_url,
            is_preview: preview,
        },
    }))
}

pub(crate) fn parse_rec_track(item: &Value, preview: bool) -> Option<Track> {
    let id = id_str(item.get("SNG_ID"))?;
    let title = item
        .get("SNG_TITLE")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = item
        .get("ART_NAME")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let duration_s = match item.get("DURATION") {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(Value::String(s)) => s.parse().unwrap_or(0),
        _ => 0,
    };
    let length_ms = if preview { PREVIEW_LENGTH_MS } else { duration_s.saturating_mul(1_000) };

    Some(common::build_track(TrackSpec {
        id: id.clone(),
        title,
        author,
        length_ms,
        uri: Some(format!("https://deezer.com/track/{id}")),
        source_name: SOURCE,
        artwork_url: cover_from_md5(item.get("ALB_PICTURE")),
        isrc: item.get("ISRC").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned),
        meta: ExtendedMeta {
            album_name: item
                .get("ALB_TITLE")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            album_url: id_str(item.get("ALB_ID"))
                .map(|aid| format!("https://www.deezer.com/album/{aid}")),
            artist_url: id_str(item.get("ART_ID"))
                .map(|aid| format!("https://www.deezer.com/artist/{aid}")),
            artist_artwork_url: cover_from_md5(item.pointer("/ARTISTS/0/ART_PICTURE")),
            preview_url: item
                .pointer("/MEDIA/0/HREF")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            is_preview: preview,
        },
    }))
}

pub(crate) fn parse_search_result(data: &Value, types: SearchTypes) -> AudioSearchResult {
    let mut out = AudioSearchResult::default();
    if types.contains(SearchType::Track) {
        out.tracks = parse_tracks(data.pointer("/tracks/data"), |i| parse_track(i, false, None));
    }
    if types.contains(SearchType::Album) {
        out.albums = data
            .pointer("/albums/data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let title = item.get("title").and_then(Value::as_str).unwrap_or_default();
                let url = item.get("link").and_then(Value::as_str)?.to_owned();
                let artwork = item.get("cover_xl").and_then(Value::as_str).map(str::to_owned);
                let author =
                    item.pointer("/artist/name").and_then(Value::as_str).map(str::to_owned);
                let total = item.get("nb_tracks").and_then(Value::as_u64);
                Some(collection_stub("album", title.to_owned(), url, artwork, author, total))
            })
            .collect();
    }
    if types.contains(SearchType::Artist) {
        out.artists = data
            .pointer("/artists/data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let name = item.get("name").and_then(Value::as_str).filter(|s| !s.is_empty())?;
                let url = item.get("link").and_then(Value::as_str)?.to_owned();
                let artwork = item.get("picture_xl").and_then(Value::as_str).map(str::to_owned);
                Some(collection_stub(
                    "artist",
                    format!("{name}'s Top Tracks"),
                    url,
                    artwork,
                    Some(name.to_owned()),
                    None,
                ))
            })
            .collect();
    }
    if types.contains(SearchType::Playlist) {
        out.playlists = data
            .pointer("/playlists/data")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let title = item.get("title").and_then(Value::as_str).unwrap_or_default();
                let url = item.get("link").and_then(Value::as_str)?.to_owned();
                let artwork = item.get("picture_xl").and_then(Value::as_str).map(str::to_owned);
                let author =
                    item.pointer("/creator/name").and_then(Value::as_str).map(str::to_owned);
                let total = item.get("nb_tracks").and_then(Value::as_u64);
                Some(collection_stub("playlist", title.to_owned(), url, artwork, author, total))
            })
            .collect();
    }
    out
}
