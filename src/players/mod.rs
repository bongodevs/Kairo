pub(crate) mod events;
pub(crate) mod filters;
pub(crate) mod manager;
pub(crate) mod player;
pub(crate) mod settings;
pub(crate) mod transition;

use std::fmt;
use std::num::NonZeroUsize;
use std::str::FromStr;

use songbird::driver::{Scheduler, SchedulerConfig, SchedulerMode};

pub(crate) fn build_scheduler() -> Scheduler {
    let mut cfg = SchedulerConfig::default();
    if let Some(n) = NonZeroUsize::new(8) {
        cfg.strategy = SchedulerMode::MaxPerThread(n);
    }
    cfg.move_expensive_tasks = true;
    Scheduler::new(cfg)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct GuildId(u64);

impl GuildId {
    pub(crate) fn parse(raw: &str) -> Option<Self> {
        u64::from_str(raw).ok().map(Self)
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
pub(crate) use settings::{CrossfadeSettings, TapeSettings};
