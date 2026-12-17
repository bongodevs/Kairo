use kairo_core::track::{Track, TrackInfo, UNKNOWN_AUTHOR};
use serde_json::Value;

use crate::source::LoadOutcome;

const ISRC_TOKEN: &str = "%ISRC%";
const QUERY_TOKEN: &str = "%QUERY%";
const DURATION_TOLERANCE_MS: u64 = 10_000;

/// Expands configured mirror templates (`%ISRC%`, `%QUERY%`) into concrete search queries.
#[must_use]
pub fn expand_queries(info: &TrackInfo, templates: &[String]) -> Vec<String> {
    let query = track_query(info);
    let isrc = info.isrc.as_deref().map(|s| s.trim().replace('-', "")).filter(|s| !s.is_empty());

    let mut out = Vec::with_capacity(templates.len());
    for raw in templates {
        let template = raw.trim();
        if template.is_empty() {
            continue;
        }
        let expanded = if template.contains(ISRC_TOKEN) {
            let Some(code) = isrc.as_deref() else {
                continue;
            };
            template.replace(ISRC_TOKEN, code).replace(QUERY_TOKEN, &query)
        } else {
            template.replace(QUERY_TOKEN, &query)
        };
        if !expanded.trim().is_empty() && !out.contains(&expanded) {
            out.push(expanded);
        }
    }
    out
}

/// Returns `Some(url)` when `pluginInfo.isPreview` is enabled on `track`.
pub(crate) fn preview_url(track: &Track) -> Result<Option<String>, String> {
    let is_preview = match track.plugin_info().get("isPreview") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(value)) => *value,
        Some(_) => return Err(String::from("track has a non-boolean isPreview field")),
    };
    if !is_preview {
        return Ok(None);
    }
    track
        .plugin_info()
        .get("previewUrl")
        .and_then(Value::as_str)
        .filter(|url| !url.is_empty())
        .map(|url| Some(url.to_owned()))
        .ok_or_else(|| String::from("track is marked isPreview without a previewUrl"))
}

/// Picks the best playable mirror candidate, matching duration closely when available.
pub(crate) fn pick_candidate(
    target: &TrackInfo,
    outcome: LoadOutcome,
    target_source: &str,
) -> Option<Track> {
    let mut candidates = match outcome {
        LoadOutcome::Track(track) => vec![track],
        LoadOutcome::Search(tracks) => tracks,
        LoadOutcome::Playlist(playlist) => playlist.into_tracks(),
        LoadOutcome::Empty | LoadOutcome::Error { .. } => return None,
    };
    candidates.retain(|track| track.info().is_some_and(|info| info.source_name != target_source));
    if candidates.is_empty() {
        return None;
    }

    let Some(target_ms) = target.length.map(|len| len.get()).filter(|&ms| ms > 0) else {
        return candidates.into_iter().next();
    };

    if let Some(pos) = candidates.iter().position(|track| {
        track
            .info()
            .and_then(|info| info.length)
            .is_some_and(|len| len.get().abs_diff(target_ms) <= DURATION_TOLERANCE_MS)
    }) {
        return Some(candidates.swap_remove(pos));
    }

    let best_idx = candidates
        .iter()
        .enumerate()
        .min_by_key(|(_, track)| {
            track
                .info()
                .and_then(|info| info.length)
                .map_or(u64::MAX, |len| len.get().abs_diff(target_ms))
        })
        .map_or(0, |(idx, _)| idx);
    Some(candidates.swap_remove(best_idx))
}

fn track_query(info: &TrackInfo) -> String {
    let author = info.author.trim();
    if author.is_empty() || author.eq_ignore_ascii_case(UNKNOWN_AUTHOR) {
        info.title.trim().to_owned()
    } else {
        format!("{} {}", info.title.trim(), author)
    }
}
