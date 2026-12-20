pub(crate) mod events;
pub(crate) mod filters;
pub(crate) mod player;
pub(crate) mod settings;
pub(crate) mod transition;

use std::collections::HashMap;
use std::fmt;
use std::num::NonZeroUsize;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use songbird::driver::{Scheduler, SchedulerConfig, SchedulerMode};

use crate::utils::locked;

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

#[derive(Default)]
pub(crate) struct PlayerRegistry {
    entries: Mutex<HashMap<GuildId, Arc<GuildPlayer>>>,
}

impl PlayerRegistry {
    pub(crate) fn get(&self, guild_id: GuildId) -> Option<Arc<GuildPlayer>> {
        locked(&self.entries).get(&guild_id).cloned()
    }

    pub(crate) fn get_or_create(
        &self,
        guild_id: GuildId,
        runtime: PlayerRuntime,
    ) -> Arc<GuildPlayer> {
        let mut guard = locked(&self.entries);
        Arc::clone(guard.entry(guild_id).or_insert_with(|| GuildPlayer::new(guild_id, runtime)))
    }

    pub(crate) fn list(&self) -> Vec<Arc<GuildPlayer>> {
        locked(&self.entries).values().cloned().collect()
    }

    pub(crate) fn counts(&self) -> (u32, u32) {
        let entries = locked(&self.entries);
        let total = u32::try_from(entries.len()).unwrap_or(u32::MAX);
        let playing =
            u32::try_from(entries.values().filter(|p| p.is_playing()).count()).unwrap_or(u32::MAX);
        (total, playing)
    }

    pub(crate) fn remove(&self, guild_id: GuildId) -> Option<Arc<GuildPlayer>> {
        locked(&self.entries).remove(&guild_id)
    }

    pub(crate) fn drain(&self) -> Vec<Arc<GuildPlayer>> {
        locked(&self.entries).drain().map(|(_, p)| p).collect()
    }
}

pub(crate) use filters::{FilterPolicy, FiltersUpdate};
pub(crate) use player::{GuildPlayer, PlayerRuntime, VoiceState};
pub(crate) use settings::{CrossfadeSettings, TapeSettings};
