//! Cumulative counters behind the Prometheus endpoint's `lavalink_*_total` series.

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex};

use crate::utils::locked;

/// `(label value, label value) -> count`, kept sorted so the exposition order is stable.
type Rows = BTreeMap<(String, String), u64>;

/// The node's cumulative counters. Recording is unconditional; the endpoint only exposes them when
/// Prometheus is enabled.
#[derive(Default)]
pub struct Counters {
    plays: Mutex<Rows>,
    loads: Mutex<Rows>,
}

/// Process-wide counters, written on the play and load paths.
pub static COUNTERS: LazyLock<Counters> = LazyLock::new(Counters::default);

impl Counters {
    /// Count one track start for `source` in `guild_id`.
    pub fn record_play(&self, source: &str, guild_id: u64) {
        *locked(&self.plays)
            .entry((source.to_owned(), guild_id.to_string()))
            .or_default() += 1;
    }

    /// Count one load result, `result` being the protocol load type.
    pub fn record_load(&self, source: &str, result: &str) {
        *locked(&self.loads)
            .entry((source.to_owned(), result.to_owned()))
            .or_default() += 1;
    }

    pub fn plays(&self) -> Vec<((String, String), u64)> {
        locked(&self.plays)
            .iter()
            .map(|(labels, count)| (labels.clone(), *count))
            .collect()
    }

    pub fn loads(&self) -> Vec<((String, String), u64)> {
        locked(&self.loads)
            .iter()
            .map(|(labels, count)| (labels.clone(), *count))
            .collect()
    }
}
