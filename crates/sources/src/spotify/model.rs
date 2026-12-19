use kairo_core::track::{Playlist, Track, TrackBuilder, TrackInfo, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use kairo_core::{Millis, SourceReference};
use serde_json::{Map, Value, json};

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
    let info = TrackInfo {
        identifier: id.clone(),
        is_seekable: true,
        author,
        length: Some(Millis::new(if preview { PREVIEW_LENGTH_MS } else { length_ms })),
        is_stream: false,
        title: title.clone(),
        uri: uri.clone(),
        source_name: String::from(SOURCE),
        artwork_url,
        isrc,
    };

    let mut plugin_info = Map::new();
    insert_opt(&mut plugin_info, "albumName", album_name);
    insert_opt(&mut plugin_info, "albumUrl", album_url);
    insert_opt(&mut plugin_info, "artistUrl", artist_url);
    insert_opt(&mut plugin_info, "artistArtworkUrl", artist_artwork_url);
    insert_opt(&mut plugin_info, "previewUrl", preview_url);
    plugin_info.insert(String::from("isPreview"), Value::Bool(preview));
    plugin_info.insert(String::from("isLocal"), Value::Bool(false));

    Some(
        TrackBuilder::new(SourceReference::with_title(id, title), info)
            .plugin_info(plugin_info)
            .build(),
    )
}

pub(crate) fn playlist_with_meta(
    name: String,
    tracks: Vec<Track>,
    url: String,
    artwork_url: Option<String>,
    author: Option<String>,
    total_tracks: Option<u64>,
) -> Playlist {
    let mut plugin_info = Map::new();
    plugin_info.insert(String::from("type"), Value::String(String::from("playlist")));
    plugin_info.insert(String::from("url"), Value::String(url));
    insert_opt(&mut plugin_info, "artworkUrl", artwork_url);
    insert_opt(&mut plugin_info, "author", author);
    if let Some(total) = total_tracks {
        plugin_info.insert(String::from("totalTracks"), Value::from(total));
    }
    Playlist::new(name, tracks).with_plugin_info(plugin_info)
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

fn insert_opt(map: &mut Map<String, Value>, key: &str, value: Option<String>) {
    map.insert(key.to_owned(), value.map_or(Value::Null, Value::String));
}
