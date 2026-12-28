use kairo_core::track::{Track, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::common::{ExtendedMeta, TrackSpec, build_track, clean_opt, id_str, unescape_html};

pub(crate) const SOURCE: &str = "nico";
pub(crate) const DEFAULT_ACTION_TRACK_ID: &str = "S1G2fKdzOl_1702504390263";
pub(crate) const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36";

#[derive(Debug, Default, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct NicoOptions {
    pub email: Option<String>,
    pub password: Option<String>,
}

pub(crate) struct DomandSelection {
    pub access_right_key: String,
    pub outputs: Vec<Vec<String>>,
}

pub(crate) fn watch_url(video_id: &str) -> String {
    format!("https://www.nicovideo.jp/watch/{video_id}")
}

fn xml_tag(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let (_, after) = xml.split_once(&open)?;
    let (inner, _) = after.split_once(&close)?;
    let trimmed = inner.trim();
    let unwrapped =
        trimmed.strip_prefix("<![CDATA[").and_then(|s| s.strip_suffix("]]>")).unwrap_or(trimmed);
    clean_opt(Some(unescape_html(unwrapped)))
}

pub(crate) fn parse_duration_ms(raw: &str) -> u64 {
    let mut total_secs = 0u64;
    for part in raw.trim().split(':') {
        let Ok(n) = part.trim().parse::<u64>() else {
            return 0;
        };
        total_secs = total_secs.saturating_mul(60).saturating_add(n);
    }
    total_secs.saturating_mul(1_000)
}

pub(crate) fn parse_thumb_xml(video_id: &str, xml: &str) -> Option<Track> {
    if xml.contains("status=\"fail\"") || !xml.contains("<thumb>") {
        return None;
    }
    let title = xml_tag(xml, "title").unwrap_or_else(|| String::from(UNKNOWN_TITLE));
    let author = xml_tag(xml, "user_nickname")
        .or_else(|| xml_tag(xml, "ch_name"))
        .unwrap_or_else(|| String::from(UNKNOWN_AUTHOR));
    let artwork_url = xml_tag(xml, "thumbnail_url");
    let length_ms = xml_tag(xml, "length").as_deref().map_or(0, parse_duration_ms);

    Some(build_track(TrackSpec {
        id: video_id.to_owned(),
        title,
        author,
        length_ms,
        uri: Some(watch_url(video_id)),
        source_name: SOURCE,
        artwork_url,
        isrc: None,
        meta: ExtendedMeta::default(),
    }))
}

pub(crate) fn extract_watch_data(html: &str) -> Option<Value> {
    for marker in ["name=\"server-response\" content=\"", "data-api-data=\""] {
        if let Some((_, after)) = html.split_once(marker)
            && let Some((raw, _)) = after.split_once('"')
        {
            let unescaped = unescape_html(raw);
            if let Ok(parsed) = serde_json::from_str::<Value>(&unescaped) {
                return Some(parsed.pointer("/data/response").cloned().unwrap_or(parsed));
            }
        }
    }
    None
}

pub(crate) fn parse_watch_track(video_id: &str, data: &Value) -> Option<Track> {
    let video = data.get("video")?;
    let title = clean_opt(video.get("title").and_then(Value::as_str).map(str::to_owned))
        .unwrap_or_else(|| String::from(UNKNOWN_TITLE));
    let author = clean_opt(
        data.pointer("/owner/nickname")
            .or_else(|| data.pointer("/channel/name"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    )
    .unwrap_or_else(|| String::from(UNKNOWN_AUTHOR));
    let length_ms =
        video.get("duration").and_then(Value::as_u64).unwrap_or(0).saturating_mul(1_000);
    let artwork_url = clean_opt(
        video
            .pointer("/thumbnail/largeUrl")
            .or_else(|| video.pointer("/thumbnail/url"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    );

    Some(build_track(TrackSpec {
        id: video_id.to_owned(),
        title,
        author,
        length_ms,
        uri: Some(watch_url(video_id)),
        source_name: SOURCE,
        artwork_url,
        isrc: None,
        meta: ExtendedMeta::default(),
    }))
}

pub(crate) fn select_domand(data: &Value) -> Option<DomandSelection> {
    let domand = data.pointer("/media/domand")?;
    let access_right_key =
        clean_opt(domand.get("accessRightKey").and_then(Value::as_str).map(str::to_owned))?;

    let best_audio = domand
        .get("audios")
        .and_then(Value::as_array)?
        .iter()
        .filter(|a| a.get("isAvailable").and_then(Value::as_bool).unwrap_or(false))
        .max_by_key(|a| a.get("bitRate").and_then(Value::as_u64).unwrap_or(0))
        .and_then(|a| a.get("id").and_then(Value::as_str))
        .map(str::to_owned)?;

    let lowest_video = domand
        .get("videos")
        .and_then(Value::as_array)
        .and_then(|arr| {
            arr.iter()
                .filter(|v| v.get("isAvailable").and_then(Value::as_bool).unwrap_or(false))
                .min_by_key(|v| v.get("bitRate").and_then(Value::as_u64).unwrap_or(u64::MAX))
        })
        .and_then(|v| v.get("id").and_then(Value::as_str))
        .map(str::to_owned);

    let pair = match lowest_video {
        Some(v) => vec![v, best_audio],
        None => vec![best_audio],
    };
    Some(DomandSelection { access_right_key, outputs: vec![pair] })
}

pub(crate) fn extract_hls_audio_url(master_m3u8: &str, base_url: &str) -> Option<String> {
    let base_prefix = base_url.split('?').next().unwrap_or(base_url);
    let base_dir = base_prefix.rsplit_once('/').map_or(base_prefix, |(d, _)| d);
    let mut best: Option<(u64, String)> = None;

    for raw in master_m3u8.lines() {
        let line = raw.trim();
        if !line.starts_with("#EXT-X-MEDIA:") || !line.contains("TYPE=AUDIO") {
            continue;
        }
        let Some(after) = line.split_once("URI=\"") else {
            continue;
        };
        let Some((uri, _)) = after.1.split_once('"') else {
            continue;
        };
        let resolved = if uri.starts_with("http://") || uri.starts_with("https://") {
            uri.to_owned()
        } else {
            let trimmed = uri.trim_start_matches("./");
            format!("{base_dir}/{trimmed}")
        };
        let is_default = u64::from(line.contains("DEFAULT=YES"));
        if best.as_ref().is_none_or(|(score, _)| is_default > *score) {
            best = Some((is_default, resolved));
        }
    }
    best.map(|(_, url)| url)
}

pub(crate) fn build_dmc_session_payload(session: &Value) -> Option<Value> {
    let videos: Vec<String> = session
        .get("videos")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    let audios: Vec<String> = session
        .get("audios")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|v| v.as_str().map(str::to_owned))
        .collect();
    if audios.is_empty() {
        return None;
    }

    let url = session.pointer("/urls/0")?;
    let use_well_known_port =
        if url.get("isWellKnownPort").and_then(Value::as_bool).unwrap_or(false) {
            "yes"
        } else {
            "no"
        };
    let use_ssl =
        if url.get("isSsl").and_then(Value::as_bool).unwrap_or(false) { "yes" } else { "no" };
    let lifetime = session.get("heartbeatLifetime").and_then(Value::as_u64).unwrap_or(120_000);
    let content_key_timeout =
        session.get("contentKeyTimeout").and_then(Value::as_u64).unwrap_or(120_000);

    Some(json!({
        "session": {
            "content_type": "movie",
            "timing_constraint": "unlimited",
            "recipe_id": session.get("recipeId")?.as_str()?,
            "content_id": session.get("contentId")?.as_str()?,
            "keep_method": { "heartbeat": { "lifetime": lifetime } },
            "content_src_id_sets": [{
                "content_src_ids": [{
                    "src_id_to_mux": {
                        "video_src_ids": videos,
                        "audio_src_ids": audios,
                    }
                }]
            }],
            "protocol": {
                "name": "http",
                "parameters": {
                    "http_parameters": {
                        "parameters": {
                            "http_output_download_parameters": {
                                "use_well_known_port": use_well_known_port,
                                "use_ssl": use_ssl,
                            }
                        }
                    }
                }
            },
            "session_operation_auth": {
                "session_operation_auth_by_signature": {
                    "token": session.get("token")?.as_str()?,
                    "signature": session.get("signature")?.as_str()?,
                }
            },
            "content_auth": {
                "auth_type": session.pointer("/authTypes/http")?.as_str()?,
                "content_key_timeout": content_key_timeout,
                "service_id": "nicovideo",
                "service_user_id": id_str(session.get("serviceUserId"))?,
            },
            "client_info": {
                "player_id": session.get("playerId")?.as_str()?,
            }
        }
    }))
}
