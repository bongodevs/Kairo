use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use super::GuildId;
use super::player::{GuildPlayer, PlayerRuntime};
use crate::utils::locked;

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

    pub(crate) fn remove(&self, guild_id: GuildId) -> Option<Arc<GuildPlayer>> {
        locked(&self.entries).remove(&guild_id)
    }

    pub(crate) fn drain(&self) -> Vec<Arc<GuildPlayer>> {
        locked(&self.entries).drain().map(|(_, p)| p).collect()
    }
}
