mod audio;
mod process;

use std::collections::HashSet;
use std::sync::{Arc, Mutex};

pub(crate) use audio::AudioBus;
use process::PluginProcess;

use crate::config::PluginConfig;
use crate::utils::locked;

pub(crate) struct PluginInfo {
    pub(crate) name: String,
    pub(crate) version: String,
}

pub(crate) struct PluginManager {
    audio_bus: Arc<AudioBus>,
    configs: Vec<PluginConfig>,
    entries: Mutex<Vec<Arc<PluginProcess>>>,
}

impl PluginManager {
    pub(crate) fn new(configs: Vec<PluginConfig>) -> Self {
        Self { audio_bus: Arc::new(AudioBus::new()), configs, entries: Mutex::new(Vec::new()) }
    }

    pub(crate) fn audio_bus(&self) -> Arc<AudioBus> {
        Arc::clone(&self.audio_bus)
    }

    pub(crate) async fn start(&self) {
        let mut names = HashSet::new();
        let mut entries = Vec::new();
        for config in &self.configs {
            if !config.enabled {
                continue;
            }
            if config.name.trim().is_empty() {
                tracing::warn!("skipping plugin with an empty name");
                continue;
            }
            if !names.insert(config.name.clone()) {
                tracing::warn!(plugin = %config.name, "skipping duplicate plugin name");
                continue;
            }
            if config.command.trim().is_empty() {
                tracing::warn!(plugin = %config.name, "skipping plugin with an empty command");
                continue;
            }
            match PluginProcess::spawn(config, Arc::clone(&self.audio_bus)) {
                Ok(process) => {
                    tracing::info!(plugin = %config.name, "plugin started");
                    entries.push(process);
                }
                Err(err) => {
                    tracing::warn!(plugin = %config.name, %err, "failed to start plugin");
                }
            }
        }
        *locked(&self.entries) = entries;
    }

    pub(crate) fn info(&self) -> Vec<PluginInfo> {
        locked(&self.entries)
            .iter()
            .map(|process| PluginInfo {
                name: process.name().to_owned(),
                version: process.version(),
            })
            .collect()
    }

    pub(crate) async fn shutdown(&self) {
        let entries = std::mem::take(&mut *locked(&self.entries));
        futures_util::future::join_all(entries.iter().map(|process| process.shutdown())).await;
    }
}
