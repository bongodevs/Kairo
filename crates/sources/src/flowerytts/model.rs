use kairo_core::SourceReference;
use kairo_core::track::{Track, TrackBuilder, TrackInfo};
use serde::Deserialize;

use crate::common::encode_uri_component;

pub(crate) const SOURCE: &str = "flowerytts";
pub(crate) const AUTHOR: &str = "flowery-tts";
pub(crate) const API_BASE: &str = "https://api.flowery.pw/v1/tts";
pub(crate) const CHAR_MAX: usize = 2048;

const ALLOWED_FORMATS: [&str; 6] = ["mp3", "ogg_opus", "ogg_vorbis", "wav", "flac", "aac"];

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct FloweryOptions {
    pub voice: Option<String>,
    pub translate: bool,
    pub silence: u32,
    pub speed: f32,
    pub audio_format: String,
}

impl Default for FloweryOptions {
    fn default() -> Self {
        Self {
            voice: None,
            translate: false,
            silence: 0,
            speed: 1.0,
            audio_format: String::from("mp3"),
        }
    }
}

pub(crate) fn build_tts_track(identifier: String, text: String) -> Track {
    let info = TrackInfo {
        identifier: identifier.clone(),
        is_seekable: false,
        author: String::from(AUTHOR),
        length: None,
        is_stream: false,
        title: text.clone(),
        uri: None,
        source_name: String::from(SOURCE),
        artwork_url: None,
        isrc: None,
    };
    TrackBuilder::new(SourceReference::with_title(identifier, text), info).build()
}

pub(crate) fn build_tts_url(
    text: &str,
    opts: &FloweryOptions,
    overrides: &[(String, String)],
) -> Result<String, String> {
    let mut voice = opts.voice.clone().filter(|v| !v.trim().is_empty());
    let mut translate = opts.translate.to_string();
    let mut silence = opts.silence.clamp(0, 10_000);
    let mut speed = opts.speed.clamp(0.5, 10.0);
    let mut audio_format = opts.audio_format.trim().to_owned();

    for (k, v) in overrides {
        match k.as_str() {
            "voice" => voice = (!v.trim().is_empty()).then(|| v.clone()),
            "translate" => translate = v.clone(),
            "silence" => {
                if let Ok(parsed) = v.trim().parse::<u32>() {
                    silence = parsed.clamp(0, 10_000);
                }
            }
            "speed" => {
                if let Ok(parsed) = v.trim().parse::<f32>()
                    && parsed.is_finite()
                {
                    speed = parsed.clamp(0.5, 10.0);
                }
            }
            "audio_format" => audio_format = v.trim().to_owned(),
            _ => {}
        }
    }

    if !ALLOWED_FORMATS.contains(&audio_format.as_str()) {
        return Err(format!("invalid Flowery TTS audio format: {audio_format}"));
    }

    let mut params = vec![(String::from("text"), text.to_owned())];
    if let Some(v) = voice {
        params.push((String::from("voice"), v));
    }
    params.push((String::from("translate"), translate));
    params.push((String::from("silence"), silence.to_string()));
    params.push((String::from("speed"), speed.to_string()));
    params.push((String::from("audio_format"), audio_format));

    let qs = params
        .into_iter()
        .map(|(k, v)| format!("{}={}", encode_uri_component(&k), encode_uri_component(&v)))
        .collect::<Vec<_>>()
        .join("&");
    Ok(format!("{API_BASE}?{qs}"))
}
