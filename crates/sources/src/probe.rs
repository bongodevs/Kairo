use std::path::Path;

use kairo_core::track::{SourceData, TrackBuilder, TrackInfo, UNKNOWN_AUTHOR, UNKNOWN_TITLE};
use kairo_core::{ExceptionSeverity, Millis, SourceReference};
use songbird::input::codecs::{get_codec_registry, get_probe};
use songbird::input::core::meta::StandardTagKey;
use songbird::input::{Input, LiveInput};

use crate::LoadOutcome;

pub(crate) async fn probe_input(
    input: Input,
    source_name: &str,
    identifier: &str,
    uri: Option<&str>,
) -> LoadOutcome {
    match input.make_playable_async(get_codec_registry(), get_probe()).await {
        Ok(playable) => {
            LoadOutcome::Track(build_probed_track(playable, source_name, identifier, uri))
        }
        Err(err) => {
            let message = err.to_string();
            LoadOutcome::Error {
                message: message.clone(),
                severity: ExceptionSeverity::Common,
                cause: message,
            }
        }
    }
}

fn build_probed_track(
    mut playable: Input,
    source_name: &str,
    identifier: &str,
    uri: Option<&str>,
) -> kairo_core::track::Track {
    let mut title = String::from(UNKNOWN_TITLE);
    let mut author = String::from(UNKNOWN_AUTHOR);
    let mut length = None;

    if let Input::Live(LiveInput::Parsed(ref mut parsed), _) = playable {
        if let Some(track) = parsed.format.default_track()
            && let (Some(tb), Some(frames)) =
                (track.codec_params.time_base, track.codec_params.n_frames)
        {
            let t = tb.calc_time(frames);
            let ms = t.seconds.saturating_mul(1_000).saturating_add((t.frac * 1_000.0) as u64);
            length = Some(Millis::new(ms));
        }
        if let Some(rev) = parsed.meta.get().and_then(|p| p.current().cloned()) {
            for tag in rev.tags() {
                match tag.std_key {
                    Some(StandardTagKey::TrackTitle) => title = tag.value.to_string(),
                    Some(StandardTagKey::Artist) => author = tag.value.to_string(),
                    _ => {}
                }
            }
        }
    }

    let info = TrackInfo {
        identifier: identifier.to_owned(),
        is_seekable: length.is_some(),
        author,
        length,
        is_stream: length.is_none(),
        title: title.clone(),
        uri: uri.map(str::to_owned),
        source_name: source_name.to_owned(),
        artwork_url: None,
        isrc: None,
    };
    TrackBuilder::new(SourceReference::with_title(identifier, title), info)
        .source_data(SourceData::Probe { name: probe_name(identifier), parameters: None })
        .build()
}

fn probe_name(identifier: &str) -> String {
    let clean = identifier.split(['?', '#']).next().unwrap_or(identifier);
    Path::new(clean)
        .extension()
        .and_then(|ext| ext.to_str())
        .filter(|ext| !ext.is_empty() && ext.len() <= 16)
        .map_or_else(|| String::from("unknown"), str::to_ascii_lowercase)
}
