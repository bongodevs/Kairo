use std::collections::BTreeMap;

use kairo_core::filters::{
    ChannelMixConfig, DistortionConfig, EchoConfig, EqualizerConfig, Filters, KaraokeConfig,
    LowPassConfig, NormalizationConfig, PassConfig, RotationConfig, TimescaleConfig, TremoloConfig,
    VibratoConfig,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

pub(crate) const FILTER_NAMES: [&str; 14] = [
    "volume",
    "equalizer",
    "karaoke",
    "timescale",
    "tremolo",
    "vibrato",
    "distortion",
    "rotation",
    "channelMix",
    "lowPass",
    "high-pass",
    "low-pass",
    "normalization",
    "echo",
];

pub(crate) fn active_filter_mask(f: &Filters) -> u16 {
    let flags = [
        (f.volume - 1.0).abs() > f32::EPSILON,
        f.equalizer.is_enabled(),
        f.karaoke.is_some_and(KaraokeConfig::is_enabled),
        f.timescale.is_some_and(TimescaleConfig::is_enabled),
        f.tremolo.is_some_and(TremoloConfig::is_enabled),
        f.vibrato.is_some_and(VibratoConfig::is_enabled),
        f.distortion.is_some_and(DistortionConfig::is_enabled),
        f.rotation.is_some_and(RotationConfig::is_enabled),
        f.channel_mix.is_some_and(ChannelMixConfig::is_enabled),
        f.low_pass.is_some_and(LowPassConfig::is_enabled),
        f.high_pass.is_some_and(PassConfig::is_enabled),
        f.cutoff_low_pass.is_some_and(PassConfig::is_enabled),
        f.normalization.is_some_and(NormalizationConfig::is_enabled),
        f.echo.is_some_and(EchoConfig::is_enabled),
    ];
    let mut mask = 0u16;
    for (idx, active) in flags.into_iter().enumerate() {
        if active {
            mask |= 1 << idx;
        }
    }
    mask
}

const ALL_ENABLED: u16 = (1 << FILTER_NAMES.len()) - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FilterPolicy {
    enabled: u16,
}

impl FilterPolicy {
    pub(crate) fn configured(settings: &BTreeMap<String, bool>) -> Self {
        let mut policy = Self::default();
        for (index, name) in FILTER_NAMES.iter().enumerate() {
            if settings.get(*name) == Some(&false) {
                policy.enabled &= !(1 << index);
            }
        }
        policy
    }

    pub(crate) fn allows(self, name: &str) -> bool {
        FILTER_NAMES
            .iter()
            .position(|candidate| *candidate == name)
            .is_none_or(|index| self.enabled & (1 << index) != 0)
    }

    pub(crate) fn enabled_names(self) -> impl Iterator<Item = &'static str> {
        FILTER_NAMES
            .into_iter()
            .enumerate()
            .filter_map(move |(index, name)| (self.enabled & (1 << index) != 0).then_some(name))
    }
}

impl Default for FilterPolicy {
    fn default() -> Self {
        Self { enabled: ALL_ENABLED }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum Omissible<T> {
    #[default]
    Omitted,
    Present(T),
}

impl<T> Omissible<Option<T>> {
    pub(crate) const fn is_some(&self) -> bool {
        matches!(self, Self::Present(Some(_)))
    }
}

impl<T> Omissible<T> {
    pub(crate) fn into_option(self) -> Option<T> {
        match self {
            Self::Omitted => None,
            Self::Present(v) => Some(v),
        }
    }
}

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Omissible<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self::Present)
    }
}

impl<T: Serialize> Serialize for Omissible<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Omitted => serializer.serialize_none(),
            Self::Present(v) => v.serialize(serializer),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FiltersUpdate {
    #[serde(default, skip_serializing_if = "omitted_or_null")]
    volume: Omissible<Option<f32>>,
    #[serde(default, skip_serializing_if = "omitted_or_null")]
    equalizer: Omissible<Option<Vec<Band>>>,
    #[serde(default, skip_serializing_if = "omitted_or_null")]
    karaoke: Omissible<Option<Karaoke>>,
    #[serde(default, skip_serializing_if = "omitted_or_null")]
    timescale: Omissible<Option<Timescale>>,
    #[serde(default, skip_serializing_if = "omitted_or_null")]
    tremolo: Omissible<Option<Modulation>>,
    #[serde(default, skip_serializing_if = "omitted_or_null")]
    vibrato: Omissible<Option<Modulation>>,
    #[serde(default, skip_serializing_if = "omitted_or_null")]
    distortion: Omissible<Option<Distortion>>,
    #[serde(default, skip_serializing_if = "omitted_or_null")]
    rotation: Omissible<Option<Rotation>>,
    #[serde(default, skip_serializing_if = "omitted_or_null")]
    channel_mix: Omissible<Option<ChannelMix>>,
    #[serde(default, skip_serializing_if = "omitted_or_null")]
    low_pass: Omissible<Option<LowPass>>,
    #[serde(default, deserialize_with = "null_as_empty_map")]
    plugin_filters: Map<String, Value>,
}

impl FiltersUpdate {
    pub(crate) fn disabled_by(&self, policy: FilterPolicy) -> Vec<&'static str> {
        FILTER_NAMES
            .into_iter()
            .filter(|name| !policy.allows(name) && self.requests(name))
            .collect()
    }

    pub(crate) fn into_parts(mut self) -> Result<(Filters, Map<String, Value>), String> {
        let high_pass = parse_plugin::<Pass>(&self.plugin_filters, "high-pass")?;
        let cutoff_low_pass = parse_plugin::<Pass>(&self.plugin_filters, "low-pass")?;
        let normalization = parse_plugin::<Normalization>(&self.plugin_filters, "normalization")?;
        let echo = parse_plugin::<Echo>(&self.plugin_filters, "echo")?;
        // Keep every non-null entry: the built-ins above map to core filters, while
        // remaining keys are plugin filter extensions resolved by PluginManager.
        self.plugin_filters.retain(|_, value| !value.is_null());
        let wire = serde_json::to_value(&self)
            .ok()
            .and_then(|v| v.as_object().cloned())
            .ok_or_else(|| String::from("failed to serialize filters"))?;
        let filters = Filters {
            volume: self.volume.into_option().flatten().unwrap_or(1.0),
            equalizer: EqualizerConfig::from_bands(
                self.equalizer
                    .into_option()
                    .flatten()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|b| (b.band, b.gain)),
            ),
            karaoke: self.karaoke.into_option().flatten().map(Into::into),
            timescale: self.timescale.into_option().flatten().map(Into::into),
            tremolo: self.tremolo.into_option().flatten().map(Into::into),
            vibrato: self.vibrato.into_option().flatten().map(Into::into),
            distortion: self.distortion.into_option().flatten().map(Into::into),
            rotation: self.rotation.into_option().flatten().map(Into::into),
            channel_mix: self.channel_mix.into_option().flatten().map(Into::into),
            low_pass: self.low_pass.into_option().flatten().map(Into::into),
            high_pass: high_pass.map(Into::into),
            cutoff_low_pass: cutoff_low_pass.map(Into::into),
            normalization: normalization.map(Into::into),
            echo: echo.map(Into::into),
        };
        filters.validate().map_err(|err| err.to_string())?;
        Ok((filters, wire))
    }

    fn requests(&self, name: &str) -> bool {
        match name {
            "volume" => self.volume.is_some(),
            "equalizer" => self.equalizer.is_some(),
            "karaoke" => self.karaoke.is_some(),
            "timescale" => self.timescale.is_some(),
            "tremolo" => self.tremolo.is_some(),
            "vibrato" => self.vibrato.is_some(),
            "distortion" => self.distortion.is_some(),
            "rotation" => self.rotation.is_some(),
            "channelMix" => self.channel_mix.is_some(),
            "lowPass" => self.low_pass.is_some(),
            plugin => self.plugin_filters.get(plugin).is_some_and(|v| !v.is_null()),
        }
    }
}

fn omitted_or_null<T>(value: &Omissible<Option<T>>) -> bool {
    matches!(value, Omissible::Omitted | Omissible::Present(None))
}

fn null_as_empty_map<'de, D>(deserializer: D) -> Result<Map<String, Value>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<Map<String, Value>>::deserialize(deserializer).map(Option::unwrap_or_default)
}

fn parse_plugin<T: for<'de> Deserialize<'de>>(
    values: &Map<String, Value>,
    name: &str,
) -> Result<Option<T>, String> {
    match values.get(name) {
        None | Some(Value::Null) => Ok(None),
        Some(val) => serde_json::from_value(val.clone())
            .map(Some)
            .map_err(|err| format!("invalid {name} filter: {err}")),
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
struct Band {
    band: usize,
    #[serde(default)]
    gain: f32,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Karaoke {
    level: f32,
    mono_level: f32,
    filter_band: f32,
    filter_width: f32,
}

impl Default for Karaoke {
    fn default() -> Self {
        Self { level: 1.0, mono_level: 1.0, filter_band: 220.0, filter_width: 100.0 }
    }
}

impl From<Karaoke> for KaraokeConfig {
    fn from(v: Karaoke) -> Self {
        Self {
            level: v.level,
            mono_level: v.mono_level,
            filter_band: v.filter_band,
            filter_width: v.filter_width,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(default)]
struct Timescale {
    speed: f64,
    pitch: f64,
    rate: f64,
}

impl Default for Timescale {
    fn default() -> Self {
        Self { speed: 1.0, pitch: 1.0, rate: 1.0 }
    }
}

impl From<Timescale> for TimescaleConfig {
    fn from(v: Timescale) -> Self {
        Self { speed: v.speed, pitch: v.pitch, rate: v.rate }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(default)]
struct Modulation {
    frequency: f32,
    depth: f32,
}

impl Default for Modulation {
    fn default() -> Self {
        Self { frequency: 2.0, depth: 0.5 }
    }
}

impl From<Modulation> for TremoloConfig {
    fn from(v: Modulation) -> Self {
        Self { frequency: v.frequency, depth: v.depth }
    }
}

impl From<Modulation> for VibratoConfig {
    fn from(v: Modulation) -> Self {
        Self { frequency: v.frequency, depth: v.depth }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Distortion {
    sin_offset: f32,
    sin_scale: f32,
    cos_offset: f32,
    cos_scale: f32,
    tan_offset: f32,
    tan_scale: f32,
    offset: f32,
    scale: f32,
}

impl Default for Distortion {
    fn default() -> Self {
        Self {
            sin_offset: 0.0,
            sin_scale: 1.0,
            cos_offset: 0.0,
            cos_scale: 1.0,
            tan_offset: 0.0,
            tan_scale: 1.0,
            offset: 0.0,
            scale: 1.0,
        }
    }
}

impl From<Distortion> for DistortionConfig {
    fn from(v: Distortion) -> Self {
        Self {
            sin_offset: v.sin_offset,
            sin_scale: v.sin_scale,
            cos_offset: v.cos_offset,
            cos_scale: v.cos_scale,
            tan_offset: v.tan_offset,
            tan_scale: v.tan_scale,
            offset: v.offset,
            scale: v.scale,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Rotation {
    rotation_hz: f64,
}

impl From<Rotation> for RotationConfig {
    fn from(v: Rotation) -> Self {
        Self { rotation_hz: v.rotation_hz }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct ChannelMix {
    left_to_left: f32,
    left_to_right: f32,
    right_to_left: f32,
    right_to_right: f32,
}

impl Default for ChannelMix {
    fn default() -> Self {
        Self { left_to_left: 1.0, left_to_right: 0.0, right_to_left: 0.0, right_to_right: 1.0 }
    }
}

impl From<ChannelMix> for ChannelMixConfig {
    fn from(v: ChannelMix) -> Self {
        Self {
            left_to_left: v.left_to_left,
            left_to_right: v.left_to_right,
            right_to_left: v.right_to_left,
            right_to_right: v.right_to_right,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(default)]
struct LowPass {
    smoothing: f32,
}

impl Default for LowPass {
    fn default() -> Self {
        Self { smoothing: 20.0 }
    }
}

impl From<LowPass> for LowPassConfig {
    fn from(v: LowPass) -> Self {
        Self { smoothing: v.smoothing }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Pass {
    cutoff_frequency: u32,
    boost_factor: f32,
}

impl Default for Pass {
    fn default() -> Self {
        Self { cutoff_frequency: 0, boost_factor: 1.0 }
    }
}

impl From<Pass> for PassConfig {
    fn from(v: Pass) -> Self {
        Self { cutoff_hz: v.cutoff_frequency, boost: v.boost_factor }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Normalization {
    max_amplitude: f32,
    adaptive: bool,
}

impl Default for Normalization {
    fn default() -> Self {
        Self { max_amplitude: 0.0, adaptive: true }
    }
}

impl From<Normalization> for NormalizationConfig {
    fn from(v: Normalization) -> Self {
        Self { max_amplitude: v.max_amplitude, adaptive: v.adaptive }
    }
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Echo {
    echo_length: f32,
    decay: f32,
}

impl From<Echo> for EchoConfig {
    fn from(v: Echo) -> Self {
        Self { length_seconds: v.echo_length, decay: v.decay }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_plugin_filter_entries_in_wire() {
        let update: FiltersUpdate = serde_json::from_value(json!({
            "pluginFilters": { "demoGain": { "gain": 0.5 }, "high-pass": { "cutoffHz": 100, "boost": 1.0 } }
        }))
        .expect("filters json");
        let (filters, wire) = update.into_parts().expect("parts");
        assert!(filters.high_pass.is_some());
        let map =
            wire.get("pluginFilters").and_then(Value::as_object).expect("pluginFilters wire map");
        assert_eq!(map.get("demoGain"), Some(&json!({ "gain": 0.5 })));
        assert!(map.contains_key("high-pass"));
    }
}
