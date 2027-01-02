pub(crate) mod events;
pub(crate) mod filters;
pub(crate) mod player;
pub(crate) mod settings;
pub(crate) mod transition;

use std::collections::HashMap;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex};

use songbird::driver::{Scheduler, SchedulerConfig};

use crate::utils::locked;

pub(crate) fn build_scheduler() -> Scheduler {
    Scheduler::new(SchedulerConfig::default())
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

struct PlayerEntry {
    player: Arc<GuildPlayer>,
    first_update: bool,
}

#[derive(Default)]
pub(crate) struct PlayerRegistry {
    entries: Mutex<HashMap<GuildId, PlayerEntry>>,
}

impl PlayerRegistry {
    pub(crate) fn get(&self, guild_id: GuildId) -> Option<Arc<GuildPlayer>> {
        locked(&self.entries).get(&guild_id).map(|entry| entry.player.clone())
    }

    pub(crate) fn get_or_create(
        &self,
        guild_id: GuildId,
        runtime: PlayerRuntime,
    ) -> (Arc<GuildPlayer>, bool) {
        let mut guard = locked(&self.entries);
        let entry =
            guard.entry(guild_id).and_modify(|entry| entry.first_update = false).or_insert_with(
                || PlayerEntry { player: GuildPlayer::new(guild_id, runtime), first_update: true },
            );
        (entry.player.clone(), entry.first_update)
    }

    pub(crate) fn discard_failed_join(&self, player: &Arc<GuildPlayer>) -> bool {
        let mut entries = locked(&self.entries);
        let id = player.guild_id();
        // A later PATCH or a delete and recreate owns the player now.
        if entries
            .get(&id)
            .is_some_and(|entry| entry.first_update && Arc::ptr_eq(&entry.player, player))
        {
            entries.remove(&id);
            return true;
        }
        false
    }

    pub(crate) fn list(&self) -> Vec<Arc<GuildPlayer>> {
        locked(&self.entries).values().map(|entry| entry.player.clone()).collect()
    }

    pub(crate) fn for_each(&self, mut f: impl FnMut(&GuildPlayer)) {
        let entries = locked(&self.entries);
        for entry in entries.values() {
            f(&entry.player);
        }
    }

    pub(crate) fn counts(&self) -> (u32, u32) {
        let entries = locked(&self.entries);
        let total = u32::try_from(entries.len()).unwrap_or(u32::MAX);
        let playing =
            u32::try_from(entries.values().filter(|entry| entry.player.is_playing()).count())
                .unwrap_or(u32::MAX);
        (total, playing)
    }

    pub(crate) fn remove(&self, guild_id: GuildId) -> Option<Arc<GuildPlayer>> {
        locked(&self.entries).remove(&guild_id).map(|entry| entry.player)
    }

    pub(crate) fn drain(&self) -> Vec<Arc<GuildPlayer>> {
        locked(&self.entries).drain().map(|(_, entry)| entry.player).collect()
    }
}

pub(crate) use filters::{FilterPolicy, FiltersUpdate};
pub(crate) use player::{GuildPlayer, PlayerRuntime, VoiceState};
pub(crate) use settings::{CrossfadeSettings, TapeSettings};
