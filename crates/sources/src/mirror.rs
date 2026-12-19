use std::collections::BTreeSet;

use kairo_core::track::{Track, TrackInfo, UNKNOWN_AUTHOR};
use serde_json::Value;

use crate::source::LoadOutcome;

const ISRC_TOKEN: &str = "%ISRC%";
const QUERY_TOKEN: &str = "%QUERY%";
const TITLE_TOKEN: &str = "%TITLE%";
const AUTHOR_TOKEN: &str = "%AUTHOR%";

const MIN_DURATION_TOLERANCE_MS: u64 = 12_000;
const MAX_DURATION_TOLERANCE_MS: u64 = 20_000;
const MIN_TITLE_DICE: f64 = 0.72;

const UNAMBIGUOUS_VARIANTS: &[&str] = &[
    "remix",
    "lofi",
    "nightcore",
    "8d",
    "instrumental",
    "karaoke",
    "acapella",
    "mashup",
    "unplugged",
    "reprise",
    "slowed",
];
const CONTEXT_VARIANTS: &[&str] = &["live", "acoustic", "cover"];
const DASH_SEPARATORS: &[&str] = &[" - ", " – ", " — ", " | "];
const NOISE_PREFIXES: &[&str] = &[
    "feat.",
    "feat ",
    "ft.",
    "ft ",
    "with ",
    "from ",
    "remastered",
    "remaster",
    "radio edit",
    "single version",
    "album version",
    "explicit",
    "clean version",
    "bonus track",
    "original mix",
    "original motion picture",
    "soundtrack",
    "official ",
    "lyric ",
    "lyrics",
    "audio",
    "music video",
    "video",
    "visualizer",
];

pub(crate) struct MirrorQuery {
    pub(crate) query: String,
    pub(crate) isrc: bool,
}

/// Expands configured mirror templates (`%ISRC%`, `%QUERY%`, `%TITLE%`, `%AUTHOR%`) into queries.
#[must_use]
pub fn expand_queries(info: &TrackInfo, templates: &[String]) -> Vec<String> {
    expand_mirror_queries(info, templates).into_iter().map(|entry| entry.query).collect()
}

pub(crate) fn expand_mirror_queries(info: &TrackInfo, templates: &[String]) -> Vec<MirrorQuery> {
    let search_title = clean_search_title(info.title.trim());
    let primary_author = primary_author_name(&info.author);
    let isrc = normalize_isrc(info.isrc.as_deref());

    let primary_query = if primary_author.is_empty() {
        search_title.clone()
    } else {
        format!("{search_title} {primary_author}")
    };
    let fallback_query =
        (!primary_author.is_empty() && search_title.len() >= 3).then_some(search_title.as_str());

    let mut out = Vec::with_capacity(templates.len() * 2);
    for template in templates.iter().map(String::as_str).map(str::trim).filter(|s| !s.is_empty()) {
        if template.contains(ISRC_TOKEN) {
            if let Some(code) = isrc.as_deref() {
                push_unique(
                    &mut out,
                    apply_tokens(
                        template,
                        Some(code),
                        &primary_query,
                        &search_title,
                        primary_author,
                    ),
                    true,
                );
            }
            continue;
        }
        push_unique(
            &mut out,
            apply_tokens(template, None, &primary_query, &search_title, primary_author),
            false,
        );
        if template.contains(QUERY_TOKEN)
            && let Some(fallback) = fallback_query
        {
            push_unique(
                &mut out,
                apply_tokens(template, None, fallback, &search_title, primary_author),
                false,
            );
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

/// Validates mirror candidates against `target` metadata and picks the highest-scoring match.
pub(crate) fn pick_candidate(
    target: &TrackInfo,
    outcome: LoadOutcome,
    target_source: &str,
    isrc_lookup: bool,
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

    let target_title = analyze_title(&target.title);
    let target_artists = collect_artists(&target.author, &target_title.featured_artists);
    let target_isrc = normalize_isrc(target.isrc.as_deref());

    let best_idx = candidates
        .iter()
        .enumerate()
        .filter_map(|(idx, track)| {
            score_candidate(
                target,
                &target_title,
                &target_artists,
                target_isrc.as_deref(),
                track.info()?,
                idx,
                isrc_lookup,
            )
            .map(|score| (score, idx))
        })
        .max_by(|(sa, ia), (sb, ib)| sa.cmp(sb).then_with(|| ib.cmp(ia)))
        .map(|(_, idx)| idx)?;

    Some(candidates.swap_remove(best_idx))
}

fn score_candidate(
    target: &TrackInfo,
    target_title: &TitleProfile,
    target_artists: &[Vec<String>],
    target_isrc: Option<&str>,
    cand: &TrackInfo,
    rank: usize,
    isrc_lookup: bool,
) -> Option<i64> {
    if cand.identifier.is_empty()
        || cand.title.trim().is_empty()
        || (cand.is_stream && !target.is_stream)
    {
        return None;
    }

    let cand_isrc = normalize_isrc(cand.isrc.as_deref());
    if target_isrc.is_some() && cand_isrc.is_some() && target_isrc != cand_isrc.as_deref() {
        return None;
    }
    let exact_isrc = target_isrc.is_some() && target_isrc == cand_isrc.as_deref();
    let isrc_match = exact_isrc || isrc_lookup;
    let cand_title = analyze_title(&cand.title);

    if !exact_isrc && target_title.variants != cand_title.variants {
        return None;
    }
    let duration_score = duration_score(target, cand, isrc_match)?;

    let title_sim = title_similarity(&target_title.core_tokens, &cand_title.core_tokens);
    if !isrc_match
        && (title_sim < MIN_TITLE_DICE
            || number_tokens_conflict(&target_title.core_tokens, &cand_title.core_tokens))
    {
        return None;
    }

    let cand_artists = collect_artists(&cand.author, &cand_title.featured_artists);
    let artist_sim = match artist_similarity(target_artists, &cand_artists, &cand_title.raw_tokens)
    {
        Some(sim) => sim,
        None if isrc_match => 0.25,
        None => return None,
    };

    let isrc_bonus = if exact_isrc {
        10_000
    } else if isrc_lookup {
        5_000
    } else {
        0
    };
    let rank_bonus = i64::try_from(20_usize.saturating_sub(rank)).unwrap_or(0);
    #[allow(clippy::cast_possible_truncation)]
    let title_points = (title_sim * 1_000.0) as i64;
    #[allow(clippy::cast_possible_truncation)]
    let artist_points = (artist_sim * 500.0) as i64;

    Some(isrc_bonus + title_points + artist_points + duration_score + rank_bonus)
}

fn duration_score(target: &TrackInfo, cand: &TrackInfo, exact_isrc: bool) -> Option<i64> {
    let Some(target_ms) = target.length.map(|len| len.get()).filter(|&ms| ms > 0) else {
        return Some(100);
    };
    let Some(cand_ms) = cand.length.map(|len| len.get()).filter(|&ms| ms > 0) else {
        return Some(100);
    };

    let diff = target_ms.abs_diff(cand_ms);
    let max_diff = (target_ms / 12).clamp(MIN_DURATION_TOLERANCE_MS, MAX_DURATION_TOLERANCE_MS);
    if diff > if exact_isrc { max_diff * 2 } else { max_diff } {
        return None;
    }
    let penalty = i64::try_from((diff.min(max_diff) * 300) / max_diff).unwrap_or(300);
    Some(300 - penalty)
}

struct TitleProfile {
    core_tokens: Vec<String>,
    raw_tokens: Vec<String>,
    variants: BTreeSet<&'static str>,
    featured_artists: Vec<Vec<String>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SegmentRole {
    Plain,
    Content,
    Noise,
    Variant,
}

struct Segment<'a> {
    raw: &'a str,
    inner: &'a str,
    role: SegmentRole,
}

fn clean_search_title(title: &str) -> String {
    let mut out = String::with_capacity(title.len());
    for seg in parse_title_segments(title) {
        if seg.role == SegmentRole::Noise {
            continue;
        }
        let piece = seg.raw.trim();
        if piece.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(piece);
    }
    let trimmed = out.trim();
    if trimmed.is_empty() { title.trim().to_owned() } else { trimmed.to_owned() }
}

fn analyze_title(title: &str) -> TitleProfile {
    let raw_tokens = tokenize(title);
    let mut variants = BTreeSet::new();
    let mut featured_artists = Vec::new();
    let mut core_tokens = Vec::new();

    for seg in parse_title_segments(title) {
        collect_featured_artists(seg.inner, &mut featured_artists);
        if seg.role != SegmentRole::Plain {
            collect_variants(seg.inner, true, &mut variants);
        }
        if matches!(seg.role, SegmentRole::Plain | SegmentRole::Content) {
            core_tokens.extend(tokenize(seg.inner));
        }
    }

    extract_token_variants(&mut core_tokens, &mut variants);
    if core_tokens.is_empty() {
        core_tokens.clone_from(&raw_tokens);
    }
    TitleProfile { core_tokens, raw_tokens, variants, featured_artists }
}

fn parse_title_segments(title: &str) -> Vec<Segment<'_>> {
    let mut segments = Vec::new();
    let mut start = 0usize;
    let bytes = title.as_bytes();
    let mut idx = 0usize;

    while idx < bytes.len() {
        let close = match bytes[idx] {
            b'(' => b')',
            b'[' => b']',
            _ => {
                idx += title[idx..].chars().next().map_or(1, char::len_utf8);
                continue;
            }
        };
        if let Some(end_rel) = find_matching_close(&title[idx + 1..], bytes[idx], close) {
            push_plain_with_dashes(&title[start..idx], &mut segments);
            let inner = &title[idx + 1..idx + 1 + end_rel];
            let raw = &title[idx..=idx + 1 + end_rel];
            segments.push(Segment { raw, inner, role: classify_modifier(inner) });
            idx += end_rel + 2;
            start = idx;
        } else {
            idx += 1;
        }
    }
    if start < title.len() {
        push_plain_with_dashes(&title[start..], &mut segments);
    }
    segments
}

fn find_matching_close(rest: &str, open: u8, close: u8) -> Option<usize> {
    let mut depth = 1usize;
    for (pos, byte) in rest.bytes().enumerate() {
        if byte == open {
            depth += 1;
        } else if byte == close {
            depth -= 1;
            if depth == 0 {
                return Some(pos);
            }
        }
    }
    None
}

fn push_plain_with_dashes<'a>(text: &'a str, out: &mut Vec<Segment<'a>>) {
    let mut head = text.trim();
    if head.is_empty() {
        return;
    }
    let mut trailing = Vec::new();
    while let Some((left, right)) = split_last_dash(head) {
        let role = classify_modifier(right);
        if role == SegmentRole::Content {
            break;
        }
        trailing.push(Segment { raw: &head[left.len()..], inner: right.trim(), role });
        head = left.trim_end();
    }
    if !head.is_empty() {
        out.push(Segment { raw: head, inner: head, role: SegmentRole::Plain });
    }
    while let Some(seg) = trailing.pop() {
        out.push(seg);
    }
}

fn split_last_dash(text: &str) -> Option<(&str, &str)> {
    DASH_SEPARATORS
        .iter()
        .filter_map(|&sep| text.rfind(sep).map(|pos| (pos, sep)))
        .max_by_key(|(pos, _)| *pos)
        .map(|(pos, sep)| (&text[..pos], &text[pos + sep.len()..]))
}

fn classify_modifier(inner: &str) -> SegmentRole {
    let mut found = BTreeSet::new();
    collect_variants(inner, true, &mut found);
    if !found.is_empty() {
        SegmentRole::Variant
    } else if is_noise_segment(inner) {
        SegmentRole::Noise
    } else {
        SegmentRole::Content
    }
}

fn is_noise_segment(inner: &str) -> bool {
    let lower = inner.trim().to_ascii_lowercase();
    if lower.is_empty() || (lower.len() == 4 && lower.bytes().all(|b| b.is_ascii_digit())) {
        return true;
    }
    NOISE_PREFIXES.iter().any(|prefix| lower.starts_with(prefix))
        || matches!(
            lower.as_str(),
            "official" | "audio" | "video" | "clean" | "explicit" | "remaster"
        )
}

fn collect_variants(text: &str, contextual: bool, out: &mut BTreeSet<&'static str>) {
    let tokens = tokenize(text);
    for token in &tokens {
        if let Some(tag) = match_variant_token(token, contextual) {
            out.insert(tag);
        }
    }
    for pair in tokens.windows(2) {
        if let Some(tag) = match_variant_bigram(&pair[0], &pair[1]) {
            out.insert(tag);
        }
    }
}

fn extract_token_variants(tokens: &mut Vec<String>, out: &mut BTreeSet<&'static str>) {
    let mut keep = Vec::with_capacity(tokens.len());
    let mut i = 0usize;
    while i < tokens.len() {
        if i + 1 < tokens.len()
            && let Some(tag) = match_variant_bigram(&tokens[i], &tokens[i + 1])
        {
            out.insert(tag);
            i += 2;
            continue;
        }
        if let Some(tag) = match_variant_token(&tokens[i], false) {
            out.insert(tag);
            i += 1;
            continue;
        }
        keep.push(tokens[i].clone());
        i += 1;
    }
    if !keep.is_empty() {
        *tokens = keep;
    }
}

fn match_variant_token(token: &str, contextual: bool) -> Option<&'static str> {
    UNAMBIGUOUS_VARIANTS.iter().find(|&&v| v == token).copied().or_else(|| {
        contextual.then(|| CONTEXT_VARIANTS.iter().find(|&&v| v == token).copied()).flatten()
    })
}

fn match_variant_bigram(a: &str, b: &str) -> Option<&'static str> {
    match (a, b) {
        ("lo", "fi") => Some("lofi"),
        ("sped", "up") => Some("spedup"),
        ("a", "cappella") | ("a", "capella") => Some("acapella"),
        ("8", "d") => Some("8d"),
        _ => None,
    }
}

fn collect_featured_artists(segment: &str, out: &mut Vec<Vec<String>>) {
    let trimmed = segment.trim();
    let lower = trimmed.to_ascii_lowercase();
    for prefix in ["feat.", "feat ", "ft.", "ft ", "with "] {
        if lower.starts_with(prefix) {
            out.extend(split_artists(trimmed[prefix.len()..].trim()));
            break;
        }
    }
}

fn title_similarity(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    if a.concat() == b.concat() {
        return 0.98;
    }
    let matched = multiset_overlap(a, b);
    let dice = (2 * matched) as f64 / (a.len() + b.len()) as f64;
    let (shorter, longer) = if a.len() <= b.len() { (a, b) } else { (b, a) };

    if shorter.len() >= 2
        && longer.len() <= shorter.len() + 4
        && (longer.starts_with(shorter) || longer.windows(shorter.len()).any(|w| w == shorter))
    {
        return (0.76 + 0.16 * dice).max(dice);
    }
    dice
}

fn number_tokens_conflict(a: &[String], b: &[String]) -> bool {
    let nums_a: BTreeSet<&str> =
        a.iter().filter(|t| t.bytes().all(|c| c.is_ascii_digit())).map(String::as_str).collect();
    let nums_b: BTreeSet<&str> =
        b.iter().filter(|t| t.bytes().all(|c| c.is_ascii_digit())).map(String::as_str).collect();
    !nums_a.is_empty() && !nums_b.is_empty() && nums_a != nums_b
}

fn artist_similarity(
    target_artists: &[Vec<String>],
    cand_artists: &[Vec<String>],
    cand_title_tokens: &[String],
) -> Option<f64> {
    if target_artists.is_empty() || cand_artists.is_empty() {
        return Some(0.5);
    }
    let mut best = 0.0_f64;
    for (t_idx, t_artist) in target_artists.iter().enumerate() {
        for c_artist in cand_artists {
            let sim = single_artist_similarity(t_artist, c_artist);
            if sim > 0.0 {
                best = best.max(if t_idx == 0 { sim } else { sim * 0.9 });
            }
        }
    }
    if best > 0.0 {
        return Some(best);
    }
    // Channel uploaders (e.g. labels) often put the primary artist name in the track title.
    if let Some(primary) = target_artists.first()
        && artist_in_tokens(primary, cand_title_tokens)
    {
        return Some(0.70);
    }
    None
}

fn single_artist_similarity(a: &[String], b: &[String]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a == b {
        return 1.0;
    }
    let joined_a = a.concat();
    let joined_b = b.concat();
    if joined_a == joined_b {
        return 0.98;
    }
    if joined_a.len() >= 4
        && joined_b.len() >= 4
        && (joined_a.contains(&joined_b) || joined_b.contains(&joined_a))
    {
        return 0.85;
    }
    let (shorter, longer) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    let sig_short: Vec<&str> =
        shorter.iter().map(String::as_str).filter(|t| !matches!(*t, "the" | "dj" | "mc")).collect();
    if !sig_short.is_empty() && sig_short.iter().all(|tok| longer.iter().any(|cand| cand == tok)) {
        return 0.85;
    }
    0.0
}

fn artist_in_tokens(artist: &[String], title_tokens: &[String]) -> bool {
    let joined = artist.concat();
    if joined.len() < 4 || title_tokens.is_empty() {
        return false;
    }
    (artist.len() >= 2 && title_tokens.windows(artist.len()).any(|w| w == artist))
        || title_tokens.iter().any(|t| t.len() >= 4 && t == &joined)
}

fn collect_artists(author: &str, featured: &[Vec<String>]) -> Vec<Vec<String>> {
    let mut artists = split_artists(author);
    for extra in featured {
        if !extra.is_empty() && !artists.contains(extra) {
            artists.push(extra.clone());
        }
    }
    artists
}

fn split_artists(author: &str) -> Vec<Vec<String>> {
    let trimmed = author.trim();
    if is_unknown_author(trimmed) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for part in trimmed.split([',', ';', '&', '/', '|']) {
        let mut tokens = tokenize(part);
        while tokens.last().is_some_and(|t| matches!(t.as_str(), "topic" | "vevo" | "official"))
            && tokens.len() > 1
        {
            tokens.pop();
        }
        for token in &mut tokens {
            if token.len() > 6 && token.ends_with("vevo") {
                token.truncate(token.len() - 4);
            }
        }
        if !tokens.is_empty() && tokens.as_slice() != ["unknown"] && !out.contains(&tokens) {
            out.push(tokens);
        }
    }
    out
}

fn primary_author_name(author: &str) -> &str {
    let trimmed = author.trim();
    if is_unknown_author(trimmed) {
        return "";
    }
    let mut end = trimmed.find([',', ';', '&', '/', '|']).unwrap_or(trimmed.len());
    let lower = trimmed[..end].to_ascii_lowercase();
    for marker in [" feat.", " feat ", " ft.", " ft ", " with "] {
        if let Some(pos) = lower.find(marker) {
            end = end.min(pos);
        }
    }
    let first = trimmed[..end].trim();
    if is_unknown_author(first) { "" } else { first }
}

fn is_unknown_author(author: &str) -> bool {
    author.is_empty()
        || author.eq_ignore_ascii_case(UNKNOWN_AUTHOR)
        || author.eq_ignore_ascii_case("various artists")
        || author.eq_ignore_ascii_case("various")
}

fn tokenize(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    for ch in text.chars() {
        if matches!(ch, '\'' | '’') {
            continue;
        }
        if ch.is_alphanumeric() {
            cur.extend(ch.to_lowercase());
        } else if !cur.is_empty() {
            tokens.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    tokens
}

fn multiset_overlap(a: &[String], b: &[String]) -> usize {
    let mut used = vec![false; b.len()];
    let mut matches = 0usize;
    for tok in a {
        if let Some((idx, _)) = b.iter().enumerate().find(|(i, cand)| !used[*i] && *cand == tok) {
            used[idx] = true;
            matches += 1;
        }
    }
    matches
}

fn normalize_isrc(isrc: Option<&str>) -> Option<String> {
    isrc.map(|raw| {
        raw.trim()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_uppercase())
            .collect::<String>()
    })
    .filter(|s| !s.is_empty())
}

fn apply_tokens(
    template: &str,
    isrc: Option<&str>,
    query: &str,
    title: &str,
    author: &str,
) -> String {
    let mut out = template.replace(QUERY_TOKEN, query);
    if let Some(code) = isrc {
        out = out.replace(ISRC_TOKEN, code);
    }
    out.replace(TITLE_TOKEN, title).replace(AUTHOR_TOKEN, author)
}

fn push_unique(out: &mut Vec<MirrorQuery>, candidate: String, isrc: bool) {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return;
    }
    if let Some(existing) = out.iter_mut().find(|existing| existing.query == trimmed) {
        existing.isrc |= isrc;
    } else {
        out.push(MirrorQuery { query: trimmed.to_owned(), isrc });
    }
}

#[cfg(test)]
mod tests {
    use kairo_core::{Millis, SourceReference, track::TrackBuilder};

    use super::*;

    fn track(
        source: &str,
        id: &str,
        title: &str,
        author: &str,
        len_ms: u64,
        isrc: Option<&str>,
    ) -> Track {
        TrackBuilder::new(
            SourceReference::with_title(id, title),
            TrackInfo {
                identifier: id.to_owned(),
                is_seekable: true,
                author: author.to_owned(),
                length: Some(Millis::new(len_ms)),
                is_stream: false,
                title: title.to_owned(),
                uri: None,
                source_name: source.to_owned(),
                artwork_url: None,
                isrc: isrc.map(str::to_owned),
            },
        )
        .build()
    }

    #[test]
    fn isrc_lookup_accepts_youtube_label_channel_and_rejects_bad_variants() {
        let target_track = track(
            "spotify",
            "sp1",
            "Pappa Cha Birthday",
            "Avadhoot Gupte",
            216_000,
            Some("INZ03-14-11432"),
        );
        let target = target_track.info().unwrap();
        let templates = vec![String::from("ytsearch:\"%ISRC%\""), String::from("ytsearch:%QUERY%")];
        let queries = expand_mirror_queries(target, &templates);
        assert_eq!(queries[0].query, "ytsearch:\"INZ031411432\"");
        assert!(queries[0].isrc);

        let label_hit = track(
            "youtube",
            "y-MB-nxgByI",
            "Pappa Cha Birthday (From \"Ghe Double\")",
            "Ekvira Music",
            216_000,
            None,
        );
        let wrong_variant = track(
            "youtube",
            "slowed1",
            "Pappa Cha Birthday (Slowed & Reverb)",
            "Ekvira Music",
            216_000,
            None,
        );
        let picked = pick_candidate(
            target,
            LoadOutcome::Search(vec![wrong_variant, label_hit]),
            "spotify",
            true,
        );
        assert_eq!(
            picked.and_then(|t| t.info().map(|i| i.identifier.clone())).as_deref(),
            Some("y-MB-nxgByI")
        );
    }
}
