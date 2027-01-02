use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use serde_json::{Value, json};

use crate::common::{ExtendedMeta, TrackSpec, build_track};
use crate::search::{AudioSearchResult, SearchType, SearchTypes, collection_stub};

pub(crate) const SOURCE: &str = "spotify";
pub(crate) const MAX_TRACKS: usize = 1_000;
const PREVIEW_LENGTH_MS: u64 = 30_000;

pub(crate) fn persisted_query(operation: &str, sha256: &str, variables: Value) -> Value {
    json!({
        "variables": variables,
        "operationName": operation,
        "extensions": {
            "persistedQuery": {
                "version": 1,
                "sha256Hash": sha256,
            }
        }
    })
}

pub(crate) fn extract_embed_session(html: &str) -> Result<(String, u64), String> {
    const START: &str = "<script id=\"__NEXT_DATA__\" type=\"application/json\">";
    const END: &str = "</script>";

    let after = html
        .split_once(START)
        .map(|(_, rest)| rest)
        .ok_or("Spotify embed missing __NEXT_DATA__")?;
    let raw = after.split_once(END).map(|(body, _)| body).ok_or("Spotify embed truncated")?;
    let root: Value =
        serde_json::from_str(raw).map_err(|err| format!("invalid Spotify embed JSON: {err}"))?;
    let session = root.pointer("/props/pageProps/state/settings/session");
    let token = session
        .and_then(|s| s.get("accessToken"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or("Spotify embed missing accessToken")?;
    let exp_ms = session
        .and_then(|s| s.get("accessTokenExpirationTimestampMs"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    Ok((token.to_owned(), exp_ms))
}

pub(crate) fn parse_track(
    raw: &Value,
    preview: bool,
    fallback_album_name: Option<&str>,
    fallback_album_url: Option<&str>,
    fallback_artwork: Option<&str>,
) -> Option<Track> {
    let data = raw
        .get("itemV2")
        .and_then(|v| v.get("data"))
        .or_else(|| raw.get("item").and_then(|v| v.get("data")))
        .or_else(|| raw.get("content").and_then(|v| v.get("data")))
        .or_else(|| raw.get("track"))
        .or_else(|| raw.get("data"))
        .unwrap_or(raw);

    if data.get("uri").and_then(Value::as_str).is_none() && data.get("id").is_none() {
        return None;
    }
    if data.get("__typename").and_then(Value::as_str) == Some("Episode") {
        return None;
    }

    let id = data
        .get("uri")
        .and_then(Value::as_str)
        .and_then(|u| u.strip_prefix("spotify:track:"))
        .or_else(|| data.get("id").and_then(Value::as_str))
        .filter(|s| !s.is_empty())?
        .to_owned();

    let title = data
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();

    let length_ms = data
        .pointer("/duration/totalMilliseconds")
        .or_else(|| data.pointer("/trackDuration/totalMilliseconds"))
        .or_else(|| data.get("duration_ms"))
        .and_then(Value::as_u64)
        .unwrap_or(0);

    let artists = data
        .pointer("/artists/items")
        .or_else(|| data.pointer("/firstArtist/items"))
        .and_then(Value::as_array);
    let author = join_artists(artists);
    let first_artist = artists.and_then(|a| a.first());
    let artist_url = first_artist
        .and_then(|a| a.get("uri"))
        .and_then(Value::as_str)
        .and_then(|u| u.strip_prefix("spotify:artist:"))
        .map(|aid| format!("https://open.spotify.com/artist/{aid}"));
    let artist_artwork_url =
        first_artist.and_then(|a| best_image(a.pointer("/visuals/avatarImage/sources")));

    let album = data.get("albumOfTrack");
    let album_name = album
        .and_then(|a| a.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or(fallback_album_name)
        .map(str::to_owned);
    let album_url = album
        .and_then(|a| a.get("uri"))
        .and_then(Value::as_str)
        .and_then(|u| u.strip_prefix("spotify:album:"))
        .map(|aid| format!("https://open.spotify.com/album/{aid}"))
        .or_else(|| fallback_album_url.map(str::to_owned));
    let artwork_url = album
        .and_then(|a| best_image(a.pointer("/coverArt/sources")))
        .or_else(|| fallback_artwork.map(str::to_owned));

    let preview_url = data
        .pointer("/previews/audioPreviews/items/0/url")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let isrc = data
        .pointer("/externalIds/isrc")
        .or_else(|| data.pointer("/external_ids/isrc"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let uri = Some(format!("https://open.spotify.com/track/{id}"));
    Some(build_track(TrackSpec {
        id,
        title,
        author,
        length_ms: if preview { PREVIEW_LENGTH_MS } else { length_ms },
        uri,
        source_name: SOURCE,
        artwork_url,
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

pub(crate) fn best_image(sources: Option<&Value>) -> Option<String> {
    let arr = sources.and_then(Value::as_array)?;
    arr.iter()
        .max_by_key(|s| s.get("height").and_then(Value::as_u64).unwrap_or(0))
        .and_then(|s| s.get("url"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn join_artists(artists: Option<&Vec<Value>>) -> String {
    let Some(arr) = artists else {
        return String::from(UNKNOWN_AUTHOR);
    };
    let names: Vec<&str> = arr
        .iter()
        .filter_map(|a| {
            a.pointer("/profile/name").or_else(|| a.get("name")).and_then(Value::as_str)
        })
        .filter(|s| !s.is_empty())
        .collect();
    if names.is_empty() { String::from(UNKNOWN_AUTHOR) } else { names.join(", ") }
}

pub(crate) fn spotify_id_to_hex(id: &str) -> Option<String> {
    if id.is_empty() {
        return None;
    }
    let mut acc = 0u128;
    for byte in id.bytes() {
        let digit = match byte {
            b'0'..=b'9' => u128::from(byte - b'0'),
            b'a'..=b'z' => u128::from(byte - b'a' + 10),
            b'A'..=b'Z' => u128::from(byte - b'A' + 36),
            _ => return None,
        };
        acc = acc.checked_mul(62)?.checked_add(digit)?;
    }
    Some(format!("{acc:032x}"))
}

pub(crate) fn parse_spclient_isrc(data: &Value) -> Option<String> {
    let entries = data.get("external_id").and_then(Value::as_array)?;
    for entry in entries {
        let kind = entry.get("type").and_then(Value::as_str)?;
        if kind.eq_ignore_ascii_case("isrc") {
            return entry
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
    }
    None
}

pub(crate) fn set_track_isrc(track: &mut Track, isrc: String) {
    let Some(mut info) = track.info().cloned() else {
        return;
    };
    info.isrc = Some(isrc);
    let data = track.source_data().clone();
    track.resolve(info, data);
}

pub(crate) fn parse_search_result(data: &Value, types: SearchTypes) -> AudioSearchResult {
    let mut out = AudioSearchResult::default();
    let Some(root) = data.pointer("/data/searchV2") else {
        return out;
    };
    if types.contains(SearchType::Track) {
        out.tracks = root
            .pointer("/tracksV2/items")
            .and_then(Value::as_array)
            .map(|items| {
                items.iter().filter_map(|i| parse_track(i, false, None, None, None)).collect()
            })
            .unwrap_or_default();
    }
    if types.contains(SearchType::Album) {
        out.albums = parse_album_stubs(root.pointer("/albumsV2/items"));
    }
    if types.contains(SearchType::Artist) {
        out.artists = parse_artist_stubs(root.pointer("/artists/items"));
    }
    if types.contains(SearchType::Playlist) {
        out.playlists = parse_playlist_stubs(root.pointer("/playlists/items"));
    }
    out
}

fn parse_album_stubs(items: Option<&Value>) -> Vec<kairo_core::track::Playlist> {
    items
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let obj = entry.get("data").unwrap_or(entry);
            let id = obj.get("uri").and_then(Value::as_str)?.strip_prefix("spotify:album:")?;
            let name = obj.get("name").and_then(Value::as_str).filter(|s| !s.is_empty())?;
            let author = obj
                .pointer("/artists/items/0/profile/name")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let artwork = best_image(obj.pointer("/coverArt/sources"));
            let total = obj.pointer("/tracks/totalCount").and_then(Value::as_u64);
            Some(collection_stub(
                "album",
                name.to_owned(),
                format!("https://open.spotify.com/album/{id}"),
                artwork,
                author,
                total,
            ))
        })
        .collect()
}

fn parse_artist_stubs(items: Option<&Value>) -> Vec<kairo_core::track::Playlist> {
    items
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let obj = entry.get("data").unwrap_or(entry);
            let id = obj.get("uri").and_then(Value::as_str)?.strip_prefix("spotify:artist:")?;
            let name =
                obj.pointer("/profile/name").and_then(Value::as_str).filter(|s| !s.is_empty())?;
            let artwork = best_image(obj.pointer("/visuals/avatarImage/sources"));
            Some(collection_stub(
                "artist",
                format!("{name}'s Top Tracks"),
                format!("https://open.spotify.com/artist/{id}"),
                artwork,
                Some(name.to_owned()),
                None,
            ))
        })
        .collect()
}

fn parse_playlist_stubs(items: Option<&Value>) -> Vec<kairo_core::track::Playlist> {
    items
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            let obj = entry.get("data").unwrap_or(entry);
            let id = obj.get("uri").and_then(Value::as_str)?.strip_prefix("spotify:playlist:")?;
            let name = obj.get("name").and_then(Value::as_str).filter(|s| !s.is_empty())?;
            let owner =
                obj.pointer("/ownerV2/data/name").and_then(Value::as_str).map(str::to_owned);
            let artwork = best_image(obj.pointer("/images/items/0/sources"));
            let total = obj.pointer("/content/totalCount").and_then(Value::as_u64);
            Some(collection_stub(
                "playlist",
                name.to_owned(),
                format!("https://open.spotify.com/playlist/{id}"),
                artwork,
                owner,
                total,
            ))
        })
        .collect()
}
