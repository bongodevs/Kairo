pub(crate) mod events;
pub(crate) mod filter_chain;
pub(crate) mod filters;
pub(crate) mod manager;
pub(crate) mod player;

use std::fmt;
use std::str::FromStr;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct GuildId(u64);

impl GuildId {
    pub(crate) const fn new(value: u64) -> Self {
        Self(value)
    }

    pub(crate) const fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for GuildId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(formatter)
    }
}

impl FromStr for GuildId {
    type Err = std::num::ParseIntError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        value.parse().map(Self)
    }
}

#[cfg(test)]
pub(crate) use filters::FILTER_NAMES;
pub(crate) use filters::{FilterPolicy, FiltersUpdate};
pub(crate) use manager::PlayerRegistry;
pub(crate) use player::{GuildPlayer, PlayerRuntime, VoiceState};
