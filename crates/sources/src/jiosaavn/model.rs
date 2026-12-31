use std::collections::HashMap;
use std::fmt::Write as _;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use des::Des;
use des::cipher::generic_array::GenericArray;
use des::cipher::{BlockDecrypt, KeyInit};
use kairo_core::track::{Track, TrackBuilder, TrackInfo, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use kairo_core::{Millis, SourceReference};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::common::insert_opt;
use crate::search::{AudioSearchResult, SearchType, SearchTypes, collection_stub};

pub(crate) const SOURCE: &str = "jiosaavn";
pub(crate) const MAX_TRACKS: usize = 1_000;
const MAX_TEXT_BYTES: usize = 8 * 1024;
const DEFAULT_LENGTH_SECONDS: u64 = 30;
const PREVIEW_LENGTH_SECONDS: u64 = 30;

pub(crate) type MediaResponse = HashMap<String, MediaDetails>;

#[derive(Debug, Deserialize)]
pub(crate) struct MediaDetails {
    pub(crate) encrypted_media_url: String,
    #[serde(default, rename = "320kbps")]
    high_quality: Value,
}

impl MediaDetails {
    pub(crate) fn high_quality(&self) -> bool {
        match &self.high_quality {
            Value::Bool(value) => *value,
            Value::String(value) => value.eq_ignore_ascii_case("true") || value == "1",
            Value::Number(value) => value.as_u64().is_some_and(|n| n != 0),
            _ => false,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ApiResponse {
    #[serde(default)]
    pub(crate) results: Vec<ApiTrack>,
    #[serde(default)]
    pub(crate) songs: Vec<ApiTrack>,
    #[serde(default)]
    pub(crate) list: Vec<ApiTrack>,
    #[serde(default, rename = "topSongs")]
    pub(crate) top_songs: Vec<ApiTrack>,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ApiTrack {
    #[serde(default)]
    pub(crate) id: String,
    #[serde(default)]
    pub(crate) title: Option<String>,
    #[serde(default)]
    pub(crate) song: Option<String>,
    #[serde(default)]
    pub(crate) primary_artists: Option<String>,
    #[serde(default)]
    pub(crate) singers: Option<String>,
    #[serde(default)]
    pub(crate) image: Option<String>,
    #[serde(default)]
    pub(crate) duration: Value,
    #[serde(default)]
    pub(crate) perma_url: Option<String>,
    #[serde(default)]
    pub(crate) album: Option<String>,
    #[serde(default)]
    pub(crate) album_url: Option<String>,
    #[serde(default)]
    pub(crate) media_preview_url: Option<String>,
    #[serde(default)]
    pub(crate) vlink: Option<String>,
    #[serde(default)]
    pub(crate) more_info: Option<MoreInfo>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct MoreInfo {
    #[serde(default)]
    pub(crate) duration: Value,
    #[serde(default)]
    pub(crate) music: Option<String>,
    #[serde(default)]
    pub(crate) album: Option<String>,
    #[serde(default)]
    pub(crate) album_url: Option<String>,
    #[serde(default)]
    pub(crate) vlink: Option<String>,
    #[serde(default, rename = "artistMap")]
    pub(crate) artist_map: Option<ArtistMap>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct ArtistMap {
    #[serde(default)]
    pub(crate) primary_artists: Vec<Artist>,
    #[serde(default)]
    pub(crate) artists: Vec<Artist>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct Artist {
    #[serde(default)]
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) perma_url: Option<String>,
    #[serde(default)]
    pub(crate) image: Option<String>,
}

pub(crate) fn missing(field: &'static str) -> String {
    format!("JioSaavn: response is missing {field}")
}

pub(crate) fn api_url(endpoint: &str, call: &str, parameters: &[(&str, &str)]) -> String {
    let mut url = String::with_capacity(endpoint.len() + 64);
    url.push_str(endpoint);
    url.push(if endpoint.contains('?') { '&' } else { '?' });
    url.push_str("__call=");
    url.push_str(&encode_query(call));
    url.push_str("&_format=json&_marker=0&cc=in");
    for (name, value) in parameters {
        url.push('&');
        url.push_str(&encode_query(name));
        url.push('=');
        url.push_str(&encode_query(value));
    }
    url
}

fn encode_query(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                encoded.push(char::from(byte));
            }
            _ => {
                let _ = write!(encoded, "%{byte:02X}");
            }
        }
    }
    encoded
}

pub(crate) fn decrypt_media_url(encrypted: &str, key: &[u8; 8]) -> Result<String, String> {
    let mut bytes = STANDARD
        .decode(encrypted)
        .map_err(|_| String::from("JioSaavn media URL is not valid Base64"))?;
    if bytes.is_empty() || !bytes.len().is_multiple_of(8) {
        return Err(String::from("JioSaavn media ciphertext is not a whole DES block"));
    }

    let cipher = Des::new(GenericArray::from_slice(key));
    for block in bytes.as_chunks_mut::<8>().0 {
        cipher.decrypt_block(GenericArray::from_mut_slice(block));
    }
    let padding = usize::from(
        bytes
            .last()
            .copied()
            .ok_or_else(|| String::from("JioSaavn media URL has invalid PKCS#7 padding"))?,
    );
    if !(1..=8).contains(&padding)
        || !bytes[bytes.len() - padding..].iter().all(|byte| usize::from(*byte) == padding)
    {
        return Err(String::from("JioSaavn media URL has invalid PKCS#7 padding"));
    }
    bytes.truncate(bytes.len() - padding);
    String::from_utf8(bytes).map_err(|_| String::from("JioSaavn media URL is not UTF-8"))
}

pub(crate) fn tracks(
    values: Vec<ApiTrack>,
    metadata_shape: bool,
    preview: bool,
) -> Result<Vec<Track>, String> {
    values
        .into_iter()
        .take(MAX_TRACKS)
        .map(|value| build_track(value, metadata_shape, preview))
        .collect()
}

pub(crate) fn tracks_from_values(value: Value, nested_song: bool) -> Result<Vec<Track>, String> {
    let values = match value {
        Value::Array(values) => values,
        Value::Object(values) => values.into_values().collect(),
        _ => Vec::new(),
    };
    values
        .into_iter()
        .filter_map(|v| if nested_song { v.get("song").cloned() } else { Some(v) })
        .take(MAX_TRACKS)
        .map(|v| {
            let item: ApiTrack = serde_json::from_value(v)
                .map_err(|err| format!("invalid JioSaavn track: {err}"))?;
            build_track(item, true, false)
        })
        .collect()
}

pub(crate) fn build_track(
    value: ApiTrack,
    metadata_shape: bool,
    preview: bool,
) -> Result<Track, String> {
    let author = bounded(author_name(&value, metadata_shape), "author")?;
    let plugin_info = extras(&value, metadata_shape, preview)?.into_map(value.perma_url.clone());
    let identifier = bounded_required(value.id, "track id")?;
    let title = bounded(
        clean(if metadata_shape { value.title.as_deref() } else { value.song.as_deref() })
            .unwrap_or_else(|| String::from(UNKNOWN_TITLE)),
        "title",
    )?;
    let duration = if preview {
        PREVIEW_LENGTH_SECONDS
    } else {
        let raw = if metadata_shape {
            value.more_info.as_ref().map(|info| &info.duration)
        } else {
            Some(&value.duration)
        };
        raw.and_then(number).unwrap_or(DEFAULT_LENGTH_SECONDS)
    };
    let uri = value.perma_url.map(|v| bounded(v, "track URI")).transpose()?;
    let artwork_url =
        value.image.map(|v| bounded(upgrade_artwork(v), "artwork URL")).transpose()?;
    let info = TrackInfo {
        identifier: identifier.clone(),
        is_seekable: true,
        author,
        length: Some(Millis::new(duration.saturating_mul(1_000))),
        is_stream: false,
        title: title.clone(),
        uri,
        source_name: String::from(SOURCE),
        artwork_url,
        isrc: None,
    };
    Ok(TrackBuilder::new(SourceReference::with_title(identifier, title), info)
        .plugin_info(plugin_info)
        .build())
}

pub(crate) fn collection_name(value: Option<String>, fallback: &str) -> Result<String, String> {
    bounded(
        value.as_deref().and_then(|v| clean(Some(v))).unwrap_or_else(|| fallback.to_owned()),
        "collection title",
    )
}

pub(crate) fn parse_autocomplete_stubs(data: &Value, types: SearchTypes) -> AudioSearchResult {
    let mut out = AudioSearchResult::default();
    let collect = |ptr: &str, f: fn(&Value, String, Option<String>) -> Option<_>| {
        data.pointer(ptr)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let url = item
                    .get("url")
                    .or_else(|| item.get("perma_url"))
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())?
                    .to_owned();
                let artwork = item
                    .get("image")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(|s| upgrade_artwork(s.to_owned()));
                f(item, url, artwork)
            })
            .collect()
    };
    if types.contains(SearchType::Album) {
        out.albums = collect("/albums/data", |item, url, artwork| {
            let title = clean(item.get("title").and_then(Value::as_str))?;
            let author = item
                .pointer("/more_info/music")
                .or_else(|| item.pointer("/more_info/primary_artists"))
                .or_else(|| item.get("description"))
                .and_then(Value::as_str)
                .and_then(|s| clean(Some(s)))
                .filter(|s| !s.is_empty());
            Some(collection_stub("album", title, url, artwork, author, None))
        });
    }
    if types.contains(SearchType::Artist) {
        out.artists = collect("/artists/data", |item, url, artwork| {
            let name =
                clean(item.get("name").or_else(|| item.get("title")).and_then(Value::as_str))?;
            Some(collection_stub(
                "artist",
                format!("{name}'s Top Tracks"),
                url,
                artwork,
                Some(name),
                None,
            ))
        });
    }
    if types.contains(SearchType::Playlist) {
        out.playlists = collect("/playlists/data", |item, url, artwork| {
            let title = clean(item.get("title").and_then(Value::as_str))?;
            let author = item
                .pointer("/more_info/firstname")
                .or_else(|| item.get("description"))
                .and_then(Value::as_str)
                .and_then(|s| clean(Some(s)))
                .filter(|s| !s.is_empty());
            let total = item.pointer("/more_info/song_count").and_then(number);
            Some(collection_stub("playlist", title, url, artwork, author, total))
        });
    }
    out
}

fn clean(value: Option<&str>) -> Option<String> {
    let raw = value?;
    if !raw.contains('&') {
        return Some(raw.to_owned());
    }
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        let after = &rest[pos..];
        if let Some(tail) = after.strip_prefix("&quot;") {
            out.push('"');
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("&#039;") {
            out.push('\'');
            rest = tail;
        } else if let Some(tail) = after.strip_prefix("&amp;") {
            out.push('&');
            rest = tail;
        } else {
            out.push('&');
            rest = &after[1..];
        }
    }
    out.push_str(rest);
    Some(out)
}

fn upgrade_artwork(value: String) -> String {
    if let Some((head, tail)) = value.split_once("150x150") {
        let mut out = String::with_capacity(value.len());
        out.push_str(head);
        out.push_str("500x500");
        out.push_str(tail);
        out
    } else {
        value
    }
}

fn bounded_optional(value: Option<String>, field: &'static str) -> Result<Option<String>, String> {
    value.map(|v| bounded(v, field)).transpose()
}

fn bounded_required(value: String, field: &'static str) -> Result<String, String> {
    if value.is_empty() {
        return Err(missing(field));
    }
    bounded(value, field)
}

fn bounded(value: String, field: &'static str) -> Result<String, String> {
    if value.len() > MAX_TEXT_BYTES {
        return Err(format!("JioSaavn field {field} exceeds {MAX_TEXT_BYTES} bytes"));
    }
    Ok(value)
}

fn number(value: &Value) -> Option<u64> {
    match value {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

fn author_name(value: &ApiTrack, metadata_shape: bool) -> String {
    if !metadata_shape {
        return clean(value.primary_artists.as_deref())
            .filter(|a| !a.is_empty())
            .or_else(|| clean(value.singers.as_deref()))
            .filter(|a| !a.is_empty())
            .unwrap_or_else(|| String::from(UNKNOWN_AUTHOR));
    }
    let more_info = value.more_info.as_ref();
    let artist_map = more_info.and_then(|info| info.artist_map.as_ref());
    let artists = artist_map
        .map(|map| if map.primary_artists.is_empty() { &map.artists } else { &map.primary_artists })
        .into_iter()
        .flatten()
        .filter_map(|artist| clean(Some(&artist.name)))
        .filter(|artist| !artist.is_empty())
        .collect::<Vec<_>>();
    if !artists.is_empty() {
        return artists.join(", ");
    }
    more_info
        .and_then(|info| clean(info.music.as_deref()))
        .filter(|a| !a.is_empty())
        .unwrap_or_else(|| String::from(UNKNOWN_AUTHOR))
}

#[derive(Debug, Default)]
struct Extras {
    album_name: Option<String>,
    album_url: Option<String>,
    artist_url: Option<String>,
    artist_artwork_url: Option<String>,
    preview_url: Option<String>,
    is_preview: bool,
}

impl Extras {
    fn into_map(self, save_uri: Option<String>) -> Map<String, Value> {
        let mut info = Map::new();
        insert_opt(&mut info, "save_uri", save_uri);
        insert_opt(&mut info, "albumUrl", self.album_url);
        insert_opt(&mut info, "albumName", self.album_name);
        insert_opt(&mut info, "previewUrl", self.preview_url);
        info.insert(String::from("isPreview"), Value::Bool(self.is_preview));
        insert_opt(&mut info, "artistUrl", self.artist_url);
        insert_opt(&mut info, "artistArtworkUrl", self.artist_artwork_url);
        info.insert(String::from("isLocal"), Value::Bool(false));
        info
    }
}

fn extras(value: &ApiTrack, metadata_shape: bool, preview: bool) -> Result<Extras, String> {
    if !metadata_shape {
        return Ok(Extras {
            album_name: bounded_optional(clean(value.album.as_deref()), "album name")?,
            album_url: bounded_optional(value.album_url.clone(), "album URL")?,
            preview_url: bounded_optional(
                value.media_preview_url.clone().or_else(|| value.vlink.clone()),
                "preview URL",
            )?,
            is_preview: preview,
            ..Extras::default()
        });
    }

    let more_info = value.more_info.as_ref();
    let artist = more_info
        .and_then(|info| info.artist_map.as_ref())
        .and_then(|map| map.primary_artists.first().or_else(|| map.artists.first()));
    Ok(Extras {
        album_name: bounded_optional(
            more_info.and_then(|info| clean(info.album.as_deref())),
            "album name",
        )?,
        album_url: bounded_optional(
            more_info.and_then(|info| info.album_url.clone()),
            "album URL",
        )?,
        artist_url: bounded_optional(artist.and_then(|a| a.perma_url.clone()), "artist URL")?,
        artist_artwork_url: bounded_optional(
            artist.and_then(|a| a.image.clone()).map(upgrade_artwork),
            "artist artwork URL",
        )?,
        preview_url: bounded_optional(
            more_info.and_then(|info| info.vlink.clone()).or_else(|| value.vlink.clone()),
            "preview URL",
        )?,
        is_preview: preview,
    })
}
