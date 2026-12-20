use std::collections::HashMap;
use std::sync::OnceLock;

use kairo_core::track::{Playlist, Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use regex::Regex;
use serde_json::Value;

use crate::common::{self, ExtendedMeta, TrackSpec, playlist_with_meta};

pub(crate) const SOURCE: &str = "amazonmusic";
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/125.0.0.0 Mobile Safari/537.36";

const BIND_TEMPLATE: &str = "TemplateListInterface.v1_0.BindTemplateMethod";
const CREATE_AND_BIND_TEMPLATE: &str = "TemplateListInterface.v1_0.CreateAndBindTemplateMethod";
const DETAIL_TEMPLATE: &str =
    "Web.TemplatesInterface.v1_0.Touch.DetailTemplateInterface.DetailTemplate";
const DESCRIPTIVE_ROW_ITEM: &str =
    "Web.TemplatesInterface.v1_0.Touch.WidgetsInterface.DescriptiveRowItemElement";
const VISUAL_TABLE: &str =
    "Web.TemplatesInterface.v1_0.Touch.WidgetsInterface.VisualTableWidgetElement";
const DESCRIPTIVE_TABLE: &str =
    "Web.TemplatesInterface.v1_0.Touch.WidgetsInterface.DescriptiveTableWidgetElement";
const DESCRIPTIVE_SHOVELER: &str =
    "Web.TemplatesInterface.v1_0.Touch.WidgetsInterface.DescriptiveShovelerWidgetElement";
const DESCRIPTIVE_LISTING: &str =
    "Web.TemplatesInterface.v1_0.Touch.WidgetsInterface.DescriptiveListingWidgetElement";

fn deeplink_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:trackAsin=|/tracks/)(?P<id>[A-Za-z0-9]+)")
            .unwrap_or_else(|e| unreachable!("valid amazon deeplink regex: {e}"))
    })
}

fn album_link_regex() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"/albums/(?P<id>[A-Za-z0-9]+)")
            .unwrap_or_else(|e| unreachable!("valid amazon album regex: {e}"))
    })
}

pub(crate) fn has_valid_template(data: &Value) -> bool {
    data.get("methods").and_then(Value::as_array).is_some_and(|methods| {
        methods.iter().any(|m| {
            m.get("interface")
                .and_then(Value::as_str)
                .is_some_and(|i| i == BIND_TEMPLATE || i == CREATE_AND_BIND_TEMPLATE)
                && m.get("template").is_some_and(|t| !t.is_null())
        })
    })
}

fn find_template(data: &Value, detail_only: bool) -> Option<&Value> {
    data.get("methods")?.as_array()?.iter().find_map(|m| {
        let iface = m.get("interface").and_then(Value::as_str)?;
        if detail_only {
            if iface != BIND_TEMPLATE && iface != CREATE_AND_BIND_TEMPLATE {
                return None;
            }
            let tpl = m.get("template")?;
            (tpl.get("interface").and_then(Value::as_str) == Some(DETAIL_TEMPLATE)).then_some(tpl)
        } else {
            (iface == BIND_TEMPLATE).then(|| m.get("template")).flatten()
        }
    })
}

pub(crate) fn parse_iso_duration_ms(raw: &str) -> u64 {
    let Some(rest) = raw.trim().strip_prefix("PT") else {
        return 0;
    };
    let mut num = 0u64;
    let mut total_s = 0u64;
    for ch in rest.bytes() {
        if ch.is_ascii_digit() {
            num = num.saturating_mul(10).saturating_add(u64::from(ch - b'0'));
        } else {
            match ch {
                b'H' => total_s = total_s.saturating_add(num.saturating_mul(3_600)),
                b'M' => total_s = total_s.saturating_add(num.saturating_mul(60)),
                b'S' => total_s = total_s.saturating_add(num),
                _ => {}
            }
            num = 0;
        }
    }
    total_s.saturating_mul(1_000)
}

pub(crate) fn parse_colon_duration_ms(raw: &str) -> u64 {
    let parts: Vec<u64> = raw.trim().split(':').filter_map(|p| p.trim().parse().ok()).collect();
    let secs = match parts.as_slice() {
        [s] => *s,
        [m, s] => m.saturating_mul(60).saturating_add(*s),
        [h, m, s] => {
            h.saturating_mul(3_600).saturating_add(m.saturating_mul(60)).saturating_add(*s)
        }
        _ => return 0,
    };
    secs.saturating_mul(1_000)
}

fn seo_scripts(main: &Value) -> Vec<Value> {
    main.pointer("/templateData/seoHead/script")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.get("innerHTML").and_then(Value::as_str))
                .filter_map(|raw| serde_json::from_str::<Value>(raw).ok())
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn parse_track(track_id: &str, data: &Value) -> Option<Track> {
    let main = find_template(data, false)?;
    let title = main
        .pointer("/headerText/text")
        .or_else(|| main.get("headerImageAltText"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE)
        .to_owned();
    let author = main
        .get("headerPrimaryText")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_AUTHOR)
        .to_owned();
    let album_name = main
        .get("headerPrimaryText2")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let artwork = main
        .get("headerImage")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut isrc = None;
    let mut length_ms = 0u64;
    let mut album_url = None;
    let mut artist_url = None;

    for ld in seo_scripts(main) {
        if ld.get("@type").and_then(Value::as_str) == Some("MusicRecording") {
            isrc = ld
                .get("isrcCode")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if let Some(dur) = ld.get("duration").and_then(Value::as_str) {
                length_ms = parse_iso_duration_ms(dur);
            }
            album_url = ld.pointer("/inAlbum/url").and_then(Value::as_str).map(str::to_owned);
            artist_url = ld.pointer("/byArtist/url").and_then(Value::as_str).map(str::to_owned);
            break;
        }
    }

    if length_ms == 0
        && let Some(widgets) = main.get("widgets").and_then(Value::as_array)
    {
        for w in widgets {
            if w.get("interface").and_then(Value::as_str) == Some(DESCRIPTIVE_ROW_ITEM)
                && let Some(s) = w.get("secondaryText3").and_then(Value::as_str)
            {
                length_ms = parse_colon_duration_ms(s);
                if length_ms > 0 {
                    break;
                }
            }
        }
    }

    Some(common::build_track(TrackSpec {
        id: track_id.to_owned(),
        title,
        author,
        length_ms,
        uri: Some(format!("https://music.amazon.com/tracks/{track_id}")),
        source_name: SOURCE,
        artwork_url: artwork,
        isrc,
        meta: ExtendedMeta {
            album_name,
            album_url,
            artist_url,
            artist_artwork_url: None,
            preview_url: None,
            is_preview: false,
        },
    }))
}

pub(crate) fn extract_durations_from_widgets(data: &Value) -> HashMap<String, u64> {
    let mut out = HashMap::new();
    let Some(main) = find_template(data, true) else {
        return out;
    };
    if let Some(widgets) = main.get("widgets").and_then(Value::as_array) {
        for w in widgets {
            for item in w.get("items").and_then(Value::as_array).into_iter().flatten() {
                let link = item
                    .pointer("/primaryLink/deeplink")
                    .or_else(|| item.pointer("/primaryTextLink/deeplink"))
                    .and_then(Value::as_str);
                let Some(tid) = link
                    .and_then(|l| deeplink_regex().captures(l))
                    .and_then(|c| c.name("id"))
                    .map(|m| m.as_str())
                else {
                    continue;
                };
                if let Some(s) = item.get("secondaryText3").and_then(Value::as_str) {
                    let ms = parse_colon_duration_ms(s);
                    if ms > 0 {
                        out.entry(tid.to_owned()).or_insert(ms);
                    }
                }
            }
        }
    }
    out
}

pub(crate) fn artist_album_ids(data: &Value, cap: usize) -> Vec<String> {
    let Some(main) = find_template(data, true) else {
        return Vec::new();
    };
    let mut ids = Vec::new();
    for w in main.get("widgets").and_then(Value::as_array).into_iter().flatten() {
        for item in w.get("items").and_then(Value::as_array).into_iter().flatten() {
            let link = item.pointer("/primaryLink/deeplink").and_then(Value::as_str).unwrap_or("");
            if !deeplink_regex().is_match(link) {
                continue;
            }
            if let Some(aid) = album_link_regex()
                .captures(link)
                .and_then(|c| c.name("id"))
                .map(|m| m.as_str().to_owned())
                && !ids.contains(&aid)
            {
                ids.push(aid);
                if ids.len() >= cap {
                    return ids;
                }
            }
        }
    }
    ids
}

fn seo_group_durations(main: &Value) -> HashMap<String, u64> {
    let mut out = HashMap::new();
    for ld in seo_scripts(main) {
        if ld.get("@type").and_then(Value::as_str) == Some("MusicGroup")
            && let Some(tracks) = ld.get("track").and_then(Value::as_array)
        {
            for t in tracks {
                let id_str = t.get("@id").and_then(Value::as_str).unwrap_or("");
                let tid = id_str.split("/tracks/").nth(1).unwrap_or(id_str);
                if !tid.is_empty()
                    && let Some(dur) = t.get("duration").and_then(Value::as_str)
                {
                    let ms = parse_iso_duration_ms(dur);
                    if ms > 0 {
                        out.insert(tid.to_owned(), ms);
                    }
                }
            }
        }
    }
    out
}

fn strip_leading_index(title: &str) -> String {
    let trimmed = title.trim();
    if let Some((digits, rest)) = trimmed.split_once(". ")
        && !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
    {
        return rest.trim_start().to_owned();
    }
    trimmed.to_owned()
}

fn parse_list_track(
    item: &Value,
    default_author: &str,
    default_artwork: Option<&str>,
    durations: &HashMap<String, u64>,
) -> Option<Track> {
    let iface = item.get("interface").and_then(Value::as_str)?;
    if !iface.contains("RowItemElement")
        && !iface.contains("HorizontalItemElement")
        && !iface.contains("VerticalItemElement")
    {
        return None;
    }
    let link = item
        .pointer("/primaryLink/deeplink")
        .or_else(|| item.pointer("/primaryTextLink/deeplink"))
        .and_then(Value::as_str)?;
    let tid = deeplink_regex().captures(link)?.name("id")?.as_str().to_owned();
    let raw_title = item
        .pointer("/primaryText/text")
        .or_else(|| item.get("primaryText"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(UNKNOWN_TITLE);
    let title = strip_leading_index(raw_title);
    let author = item
        .get("secondaryText1")
        .or_else(|| item.get("secondaryText"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_author)
        .to_owned();
    let artwork = item
        .get("image")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| default_artwork.map(str::to_owned));
    let length_ms = item
        .get("secondaryText3")
        .and_then(Value::as_str)
        .map(parse_colon_duration_ms)
        .filter(|&ms| ms > 0)
        .or_else(|| durations.get(&tid).copied())
        .unwrap_or(0);

    Some(common::build_track(TrackSpec {
        id: tid.clone(),
        title,
        author,
        length_ms,
        uri: Some(format!("https://music.amazon.com/tracks/{tid}")),
        source_name: SOURCE,
        artwork_url: artwork,
        isrc: None,
        meta: ExtendedMeta {
            album_name: None,
            album_url: None,
            artist_url: None,
            artist_artwork_url: None,
            preview_url: None,
            is_preview: false,
        },
    }))
}

pub(crate) fn parse_collection(
    id: &str,
    kind_plural: &str,
    kind_meta: &str,
    data: &Value,
    extra_durations: &HashMap<String, u64>,
) -> Option<Playlist> {
    let main = find_template(data, true)?;
    let name = main
        .pointer("/headerText/text")
        .or_else(|| main.get("headerText"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or("Amazon Music")
        .to_owned();
    let author = main
        .get("headerPrimaryText")
        .and_then(Value::as_str)
        .map(|s| s.strip_prefix("Curated by ").unwrap_or(s))
        .filter(|s| !s.is_empty())
        .unwrap_or(&name)
        .to_owned();
    let artwork = main
        .get("headerImage")
        .or_else(|| main.get("backgroundImage"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let mut durations = extra_durations.clone();
    durations.extend(seo_group_durations(main));

    let mut tracks = Vec::new();
    for w in main.get("widgets").and_then(Value::as_array).into_iter().flatten() {
        let iface = w.get("interface").and_then(Value::as_str).unwrap_or("");
        if matches!(iface, VISUAL_TABLE | DESCRIPTIVE_TABLE | DESCRIPTIVE_SHOVELER) {
            for item in w.get("items").and_then(Value::as_array).into_iter().flatten() {
                if let Some(track) = parse_list_track(item, &author, artwork.as_deref(), &durations)
                {
                    tracks.push(track);
                }
            }
        }
    }
    if tracks.is_empty() {
        return None;
    }
    let total = u64::try_from(tracks.len()).ok();
    Some(playlist_with_meta(
        kind_meta,
        name,
        tracks,
        format!("https://music.amazon.com/{kind_plural}/{id}"),
        artwork,
        Some(author),
        total,
    ))
}

pub(crate) fn parse_search_tracks(data: &Value) -> Vec<Track> {
    let Some(main) = find_template(data, false) else {
        return Vec::new();
    };
    let empty = HashMap::new();
    let mut tracks = Vec::new();
    for w in main.get("widgets").and_then(Value::as_array).into_iter().flatten() {
        if w.get("interface").and_then(Value::as_str) == Some(DESCRIPTIVE_LISTING) {
            for item in w.get("items").and_then(Value::as_array).into_iter().flatten() {
                if let Some(track) = parse_list_track(item, UNKNOWN_AUTHOR, None, &empty) {
                    tracks.push(track);
                }
            }
        }
    }
    tracks
}
