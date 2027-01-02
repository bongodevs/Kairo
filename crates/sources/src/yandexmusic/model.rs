use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use md5::{Digest, Md5};
use serde_json::Value;

use crate::common::{self, ExtendedMeta, TrackSpec, id_str, parse_tracks};
use crate::search::{AudioSearchResult, SearchType, SearchTypes, collection_stub};

pub(crate) const SOURCE: &str = "yandexmusic";
const SIGN_SALT: &str = "XGRlBW9FXlekgbPrRHuSiA";

pub(crate) fn cover_uri(obj: &Value) -> Option<String> {
    let raw = obj
        .get("ogImage")
        .or_else(|| obj.get("coverUri"))
        .or_else(|| obj.pointer("/cover/uri"))
        .or_else(|| obj.pointer("/cover/itemsUri/0"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let trimmed =
        raw.strip_prefix("https://").or_else(|| raw.strip_prefix("http://")).unwrap_or(raw);
    Some(format!("https://{}", trimmed.replace("%%", "400x400")))
}

fn parse_artists(track: &Value) -> String {
    if track.pointer("/major/name").and_then(Value::as_str) == Some("PODCASTS")
        && let Some(pod) =
            track.pointer("/albums/0/title").and_then(Value::as_str).filter(|s| !s.is_empty())
    {
        return pod.to_owned();
    }
    let list = track
        .get("artists")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .or_else(|| track.pointer("/matchedTrack/artists").and_then(Value::as_array));
    let joined = list
        .map(|arr| {
            arr.iter()
                .filter_map(|a| a.get("name").and_then(Value::as_str))
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    if joined.is_empty() { String::from(UNKNOWN_AUTHOR) } else { joined }
}

pub(crate) fn parse_track(raw: &Value, domain: &str) -> Option<Track> {
    let item = raw.get("track").filter(|v| v.is_object()).unwrap_or(raw);
    if item.get("available").and_then(Value::as_bool) == Some(false) {
        return None;
    }
    let id = id_str(item.get("id"))?;
    let title = item
        .get("title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = parse_artists(item);
    let length_ms = item.get("durationMs").and_then(Value::as_u64).unwrap_or(0);
    let album_name = item
        .pointer("/albums/0/title")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let album_url = id_str(item.pointer("/albums/0/id"))
        .map(|aid| format!("https://music.yandex.{domain}/album/{aid}"));
    let artist_url = id_str(item.pointer("/artists/0/id"))
        .map(|aid| format!("https://music.yandex.{domain}/artist/{aid}"));
    let artist_art = item.pointer("/artists/0").and_then(cover_uri);

    Some(common::build_track(TrackSpec {
        id: id.clone(),
        title,
        author,
        length_ms,
        uri: Some(format!("https://music.yandex.{domain}/track/{id}")),
        source_name: SOURCE,
        artwork_url: cover_uri(item),
        isrc: None,
        meta: ExtendedMeta {
            album_name,
            album_url,
            artist_url,
            artist_artwork_url: artist_art,
            preview_url: None,
            is_preview: false,
        },
    }))
}

fn xml_tag<'a>(xml: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let (_, after) = xml.split_once(&open)?;
    let (val, _) = after.split_once(&close)?;
    Some(val.trim())
}

pub(crate) fn build_mp3_url(download_info_xml: &str) -> Result<String, String> {
    let host = xml_tag(download_info_xml, "host")
        .ok_or_else(|| String::from("Yandex XML missing host"))?;
    let path = xml_tag(download_info_xml, "path")
        .ok_or_else(|| String::from("Yandex XML missing path"))?;
    let ts =
        xml_tag(download_info_xml, "ts").ok_or_else(|| String::from("Yandex XML missing ts"))?;
    let s = xml_tag(download_info_xml, "s").ok_or_else(|| String::from("Yandex XML missing s"))?;
    let sign_input = format!("{SIGN_SALT}{path}{s}");
    let md5_hex = hex::encode(Md5::digest(sign_input.as_bytes()));
    Ok(format!("https://{host}/get-mp3/{md5_hex}/{ts}{path}"))
}

pub(crate) fn parse_search_result(data: &Value, types: SearchTypes) -> AudioSearchResult {
    let mut out = AudioSearchResult::default();
    let Some(result) = data.get("result") else {
        return out;
    };
    if types.contains(SearchType::Track) {
        out.tracks = parse_tracks(result.pointer("/tracks/results"), |i| parse_track(i, "com"));
    }
    if types.contains(SearchType::Album) {
        out.albums = result
            .pointer("/albums/results")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|a| a.get("available").and_then(Value::as_bool) != Some(false))
            .filter_map(|album| {
                let id = id_str(album.get("id"))?;
                let title = album.get("title").and_then(Value::as_str).unwrap_or_default();
                let total = album.get("trackCount").and_then(Value::as_u64);
                Some(collection_stub(
                    "album",
                    title.to_owned(),
                    format!("https://music.yandex.com/album/{id}"),
                    cover_uri(album),
                    Some(parse_artists(album)),
                    total,
                ))
            })
            .collect();
    }
    if types.contains(SearchType::Artist) {
        out.artists = result
            .pointer("/artists/results")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|artist| {
                let id = id_str(artist.get("id"))?;
                let name = artist.get("name").and_then(Value::as_str).filter(|s| !s.is_empty())?;
                Some(collection_stub(
                    "artist",
                    format!("{name}'s Top Tracks"),
                    format!("https://music.yandex.com/artist/{id}"),
                    cover_uri(artist),
                    Some(name.to_owned()),
                    None,
                ))
            })
            .collect();
    }
    if types.contains(SearchType::Playlist) {
        out.playlists = result
            .pointer("/playlists/results")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|playlist| {
                let uid = id_str(playlist.pointer("/owner/uid"))?;
                let kind = id_str(playlist.get("kind"))?;
                let title = playlist.get("title").and_then(Value::as_str).unwrap_or_default();
                let owner = playlist
                    .pointer("/owner/name")
                    .or_else(|| playlist.pointer("/owner/login"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let total = playlist.get("trackCount").and_then(Value::as_u64);
                Some(collection_stub(
                    "playlist",
                    title.to_owned(),
                    format!("https://music.yandex.com/users/{uid}/playlists/{kind}"),
                    cover_uri(playlist),
                    owner,
                    total,
                ))
            })
            .collect();
    }
    out
}
