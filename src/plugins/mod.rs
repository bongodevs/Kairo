mod audio;
pub(crate) mod filters;
pub(crate) mod media_stream;
mod native;
pub(crate) mod player_api;
mod process;
pub(crate) mod rest;
mod sources;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub(crate) use audio::{AudioBus, GuildAudioTap};
use filters::PluginFilterInstance;
use kairo_plugin_api::PluginRegistrar;
pub(crate) use media_stream::{MediaStreamService, StreamDescriptor};
pub(crate) use native::NativePlugin;
use process::PluginProcess;
use sources::PluginSourceKind;

use crate::config::PluginConfig;
use crate::server::SessionStore;
use crate::telemetry::metrics::AppMetrics;
use crate::utils::locked;
use kairo_sources::SourceRegistry;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum HostRuntime {
    Native,
    Legacy,
}

pub(crate) struct PluginInfo {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) api_version: Option<u32>,
    pub(crate) capabilities: Vec<String>,
}

pub(crate) trait HostDispatch: Send + Sync {
    fn host_call(
        &self,
        plugin: &str,
        runtime: HostRuntime,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String>;
}

pub(crate) struct NativeEntry {
    pub(crate) plugin: Arc<NativePlugin>,
    pub(crate) registrar: PluginRegistrar,
    pub(crate) hook_config: Mutex<serde_json::Value>,
}

pub(crate) struct HostServices {
    pub(crate) sessions: Arc<SessionStore>,
    pub(crate) streams: Arc<MediaStreamService>,
    pub(crate) metrics: Arc<AppMetrics>,
    pub(crate) sources: Arc<SourceRegistry>,
    pub(crate) codecs: Arc<kairo_core::track::codec::TrackCodecs>,
    pub(crate) scheduler: songbird::driver::Scheduler,
    pub(crate) bitrate: songbird::driver::Bitrate,
    pub(crate) connect_timeout: std::time::Duration,
    pub(crate) default_crossfade: Option<kairo_filter::CrossfadeOptions>,
    pub(crate) frame_buffer_duration: std::time::Duration,
    pub(crate) start: std::time::Instant,
    pub(crate) stuck_threshold: std::time::Duration,
    pub(crate) handle: tokio::runtime::Handle,
    pub(crate) plugins: std::sync::Weak<PluginManager>,
}

pub(crate) struct PluginManager {
    audio_bus: Arc<AudioBus>,
    configs: Vec<PluginConfig>,
    plugins_dir: Option<String>,
    legacy: Mutex<Vec<Arc<PluginProcess>>>,
    native: Mutex<Vec<Arc<NativeEntry>>>,
    services: Mutex<Option<HostServices>>,
}

impl PluginManager {
    pub(crate) fn new(configs: Vec<PluginConfig>, plugins_dir: Option<String>) -> Self {
        Self {
            audio_bus: Arc::new(AudioBus::new()),
            configs,
            plugins_dir,
            legacy: Mutex::new(Vec::new()),
            native: Mutex::new(Vec::new()),
            services: Mutex::new(None),
        }
    }

    pub(crate) fn audio_bus(&self) -> Arc<AudioBus> {
        Arc::clone(&self.audio_bus)
    }

    pub(crate) fn attach_services(&self, services: HostServices) {
        *locked(&self.services) = Some(services);
    }

    pub(crate) fn services(&self) -> Option<HostServices> {
        locked(&self.services).as_ref().map(|services| HostServices {
            sessions: Arc::clone(&services.sessions),
            streams: Arc::clone(&services.streams),
            metrics: Arc::clone(&services.metrics),
            sources: Arc::clone(&services.sources),
            codecs: Arc::clone(&services.codecs),
            scheduler: services.scheduler.clone(),
            bitrate: services.bitrate,
            connect_timeout: services.connect_timeout,
            default_crossfade: services.default_crossfade,
            frame_buffer_duration: services.frame_buffer_duration,
            start: services.start,
            stuck_threshold: services.stuck_threshold,
            handle: services.handle.clone(),
            plugins: services.plugins.clone(),
        })
    }

    /// Loads native plugins and spawns legacy process plugins. Synchronous so plugin
    /// sources are visible to the source registry before the router starts.
    pub(crate) fn start(self: &Arc<Self>, sources: &mut SourceRegistry) {
        let mut legacy_entries = Vec::new();
        let mut native_entries = Vec::new();
        let mut names = HashSet::new();
        let mut loaded_paths = HashSet::new();

        for config in &self.configs {
            if !config.enabled {
                continue;
            }
            let path = config.path.as_deref().map(str::trim).filter(|p| !p.is_empty());
            if let Some(path) = path {
                let display_name = if config.name.trim().is_empty() {
                    Path::new(path)
                        .file_stem()
                        .and_then(|s| s.to_str())
                        .map_or_else(|| String::from("plugin"), str::to_owned)
                } else {
                    config.name.clone()
                };
                if !names.insert(display_name.clone()) {
                    tracing::warn!(plugin = %display_name, "skipping duplicate plugin name");
                    continue;
                }
                let config_value = serde_json::to_value(&config.config).unwrap_or_default();
                if let Some(entry) = self.load_native(Path::new(path), &display_name, config_value)
                {
                    tracing::info!(plugin = %entry.plugin.name, version = %entry.plugin.metadata.version, "native plugin loaded");
                    loaded_paths.insert(PathBuf::from(path));
                    native_entries.push(entry);
                }
                continue;
            }
            if config.command.trim().is_empty() {
                tracing::warn!(plugin = %config.name, "skipping plugin with neither path nor command");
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
            match PluginProcess::spawn(config, Arc::clone(&self.audio_bus)) {
                Ok(process) => {
                    tracing::info!(plugin = %config.name, "plugin started");
                    legacy_entries.push(process);
                }
                Err(err) => {
                    tracing::warn!(plugin = %config.name, %err, "failed to start plugin");
                }
            }
        }

        if let Some(dir) = self.plugins_dir.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
            for path in native::plugin_paths_from_dir(Path::new(dir)) {
                if loaded_paths.contains(&path) {
                    continue;
                }
                let stem = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("plugin")
                    .trim_start_matches("lib")
                    .to_owned();
                if !names.insert(stem.clone()) {
                    continue;
                }
                if let Some(entry) = self.load_native(&path, &stem, serde_json::json!({})) {
                    tracing::info!(plugin = %entry.plugin.name, version = %entry.plugin.metadata.version, "native plugin loaded from directory");
                    native_entries.push(entry);
                }
            }
        }

        for entry in &native_entries {
            register_entry_sources(entry, sources);
        }

        *locked(&self.legacy) = legacy_entries;
        *locked(&self.native) = native_entries;
    }

    fn load_native(
        self: &Arc<Self>,
        path: &Path,
        config_name: &str,
        config: serde_json::Value,
    ) -> Option<Arc<NativeEntry>> {
        let dispatch: Arc<dyn HostDispatch> = self.clone();
        let bridge = Arc::new(native::HostBridge::new(
            Arc::downgrade(&dispatch),
            HostRuntime::Native,
            config_name.to_owned(),
        ));
        let plugin = match NativePlugin::load(path, bridge, config_name) {
            Ok(plugin) => plugin,
            Err(err) => {
                tracing::warn!(plugin = config_name, path = %path.display(), %err, "failed to load native plugin");
                return None;
            }
        };
        let registrar = match plugin.load_registrar(&config) {
            Ok(registrar) => registrar,
            Err(err) => {
                tracing::warn!(plugin = %plugin.name, %err, "plugin on_load failed");
                plugin.shutdown();
                return None;
            }
        };
        let entry = Arc::new(NativeEntry {
            plugin,
            registrar,
            hook_config: Mutex::new(serde_json::Value::Null),
        });
        // AudioPlayerManagerConfiguration equivalent: plugins may inspect/return manager config.
        if !entry.registrar.player_manager_hooks.is_empty() {
            match entry.plugin.call_value(
                "playerManager.configure",
                serde_json::json!({
                    "kairoVersion": env!("CARGO_PKG_VERSION"),
                    "hooks": entry.registrar.player_manager_hooks.iter().map(|h| h.name.clone()).collect::<Vec<_>>(),
                }),
            ) {
                Ok(value) => *locked(&entry.hook_config) = value,
                Err(err) => tracing::warn!(plugin = %entry.plugin.name, %err, "playerManager.configure failed"),
            }
        }
        Some(entry)
    }

    pub(crate) fn info(&self) -> Vec<PluginInfo> {
        let mut out: Vec<PluginInfo> = locked(&self.native)
            .iter()
            .map(|entry| PluginInfo {
                name: entry.plugin.name.clone(),
                version: entry.plugin.metadata.version.clone(),
                api_version: Some(entry.plugin.metadata.api_version),
                capabilities: capability_names(&entry.registrar),
            })
            .collect();
        out.extend(locked(&self.legacy).iter().map(|process| PluginInfo {
            name: process.name().to_owned(),
            version: process.version(),
            api_version: None,
            capabilities: Vec::new(),
        }));
        out
    }

    pub(crate) fn native_entries(&self) -> Vec<Arc<NativeEntry>> {
        locked(&self.native).clone()
    }

    fn find_native(&self, name: &str) -> Option<Arc<NativeEntry>> {
        locked(&self.native).iter().find(|entry| entry.plugin.name == name).cloned()
    }

    pub(crate) fn call_plugin(
        &self,
        plugin_name: &str,
        method: &str,
        params: serde_json::Value,
    ) -> Result<serde_json::Value, String> {
        let entry = self
            .find_native(plugin_name)
            .ok_or_else(|| format!("plugin {plugin_name} is not loaded"))?;
        entry.plugin.call_value(method, params)
    }

    /// Registers source payload codecs for every plugin source/source probe so encoded
    /// tracks keep pluginInfo and opaque source data round-trippable.
    pub(crate) fn register_codecs(&self, codecs: &mut kairo_core::track::codec::TrackCodecs) {
        for entry in self.native_entries() {
            let names = entry
                .registrar
                .sources
                .iter()
                .map(|source| source.name.clone())
                .chain(entry.registrar.probes.iter().map(|probe| probe.name.clone()));
            for name in names {
                if name.trim().is_empty() {
                    continue;
                }
                if let Err(err) = codecs.register(sources::PluginTrackCodec::new(name.clone())) {
                    tracing::debug!(plugin = %entry.plugin.name, source = %name, %err, "plugin source codec not registered");
                }
            }
        }
    }

    pub(crate) fn plugin_filter_names(&self) -> Vec<String> {
        let mut names = Vec::new();
        for entry in self.native_entries() {
            for filter in &entry.registrar.filters {
                if !names.contains(&filter.name) {
                    names.push(filter.name.clone());
                }
            }
        }
        names
    }

    pub(crate) fn has_plugin_filter(&self, name: &str) -> Option<String> {
        for entry in self.native_entries() {
            if entry.registrar.filters.iter().any(|filter| filter.name == name) {
                return Some(entry.plugin.name.clone());
            }
        }
        None
    }

    pub(crate) fn create_filter_instance(
        &self,
        player_id: &str,
        guild_id: u64,
        name: &str,
        config: serde_json::Value,
    ) -> Option<PluginFilterInstance> {
        let plugin_name = self.has_plugin_filter(name)?;
        let params = serde_json::json!({
            "playerId": player_id,
            "guildId": guild_id,
            "name": name,
            "config": config,
        });
        match self.call_plugin(&plugin_name, "filter.create", params) {
            Ok(value) => match value.get("handle").and_then(|v| v.as_str()) {
                Some(handle) if !handle.is_empty() => {
                    Some(PluginFilterInstance { plugin: plugin_name, handle: handle.to_owned() })
                }
                _ => {
                    tracing::warn!(plugin = %plugin_name, filter = name, "filter.create returned no handle");
                    None
                }
            },
            Err(err) => {
                tracing::warn!(plugin = %plugin_name, filter = name, %err, "filter.create failed");
                None
            }
        }
    }

    pub(crate) fn destroy_filter_instance(&self, instance: &PluginFilterInstance) {
        let _ = self.call_plugin(
            &instance.plugin,
            "filter.destroy",
            serde_json::json!({ "handle": instance.handle }),
        );
    }

    pub(crate) fn process_filter(
        &self,
        instance: &PluginFilterInstance,
        pcm_base64: &str,
        channels: u16,
        sample_rate: u32,
    ) -> Result<String, String> {
        let entry = self
            .find_native(&instance.plugin)
            .ok_or_else(|| format!("plugin {} is not loaded", instance.plugin))?;
        let params = serde_json::json!({
            "handle": instance.handle,
            "pcmBase64": pcm_base64,
            "channels": channels,
            "sampleRate": sample_rate,
        });
        let value = entry.plugin.call_value("filter.process", params)?;
        value
            .get("pcmBase64")
            .and_then(|v| v.as_str())
            .map(str::to_owned)
            .ok_or_else(|| String::from("filter.process returned no pcmBase64"))
    }

    /// Dispatches a plugin event off the async runtime. Bounded per-plugin callbacks keep
    /// event handlers from stalling player/websocket tasks.
    pub(crate) fn emit_event(self: &Arc<Self>, event: &str, data: serde_json::Value) {
        if self.native_entries().is_empty() {
            return;
        }
        if tokio::runtime::Handle::try_current().is_ok() {
            let manager = Arc::clone(self);
            let event = event.to_owned();
            drop(tokio::task::spawn_blocking(move || manager.dispatch_event(&event, data)));
        } else {
            self.dispatch_event(event, data);
        }
    }

    pub(crate) fn dispatch_event(&self, event: &str, data: serde_json::Value) {
        for entry in self.native_entries() {
            let wants = entry.registrar.event_handlers.iter().any(|handler| {
                handler.events.is_empty()
                    || handler.events.iter().any(|name| name == event || name == "*")
            });
            if !wants {
                continue;
            }
            if let Err(err) = entry
                .plugin
                .call_value("event.handle", serde_json::json!({ "event": event, "data": data }))
            {
                tracing::warn!(plugin = %entry.plugin.name, event, %err, "event handler failed");
            }
        }
    }

    pub(crate) fn modify_track_plugin_info(&self, track: &mut kairo_core::track::Track) {
        let info = track.info();
        let track_value = serde_json::json!({
            "identifier": info.map(|i| i.identifier.clone()).unwrap_or_default(),
            "title": info.map(|i| i.title.clone()).unwrap_or_default(),
            "author": info.map(|i| i.author.clone()).unwrap_or_default(),
            "uri": info.and_then(|i| i.uri.clone()),
            "sourceName": info.map(|i| i.source_name.clone()).unwrap_or_default(),
            "length": info.and_then(|i| i.length.map(|l| l.get())),
            "isStream": info.is_some_and(|i| i.is_stream),
        });
        let mut plugin_info = track.plugin_info().clone();
        for entry in self.native_entries() {
            if !entry.registrar.info_modifiers.iter().any(|m| m.track) {
                continue;
            }
            let params = serde_json::json!({
                "pluginInfo": plugin_info,
                "track": track_value,
            });
            match entry.plugin.call_value("info.modifyTrack", params) {
                Ok(value) => {
                    if let Ok(map) =
                        serde_json::from_value::<serde_json::Map<String, serde_json::Value>>(value)
                    {
                        for (key, value) in map {
                            plugin_info.insert(key, value);
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(plugin = %entry.plugin.name, %err, "info.modifyTrack failed")
                }
            }
        }
        track.set_plugin_info(plugin_info);
    }

    pub(crate) fn modify_playlist_plugin_info(
        &self,
        playlist: kairo_core::track::Playlist,
    ) -> kairo_core::track::Playlist {
        let mut plugin_info = playlist.plugin_info().clone();
        let value = serde_json::json!({
            "name": playlist.name(),
            "selectedTrack": playlist.selected_track_index(),
            "trackCount": playlist.tracks().len(),
        });
        for entry in self.native_entries() {
            if !entry.registrar.info_modifiers.iter().any(|m| m.playlist) {
                continue;
            }
            let params = serde_json::json!({
                "pluginInfo": plugin_info,
                "playlist": value,
            });
            match entry.plugin.call_value("info.modifyPlaylist", params) {
                Ok(result) => {
                    if let Ok(map) =
                        serde_json::from_value::<serde_json::Map<String, serde_json::Value>>(result)
                    {
                        for (key, value) in map {
                            plugin_info.insert(key, value);
                        }
                    }
                }
                Err(err) => {
                    tracing::warn!(plugin = %entry.plugin.name, %err, "info.modifyPlaylist failed")
                }
            }
        }
        playlist.with_plugin_info(plugin_info)
    }

    pub(crate) async fn shutdown(&self) {
        let legacy = std::mem::take(&mut *locked(&self.legacy));
        futures_util::future::join_all(legacy.iter().map(|process| process.shutdown())).await;
        let native = std::mem::take(&mut *locked(&self.native));
        for entry in native {
            let name = entry.plugin.name.clone();
            let plugin = Arc::clone(&entry.plugin);
            let result = tokio::task::spawn_blocking(move || plugin.shutdown()).await;
            if let Err(err) = result {
                tracing::warn!(plugin = %name, %err, "plugin shutdown task failed");
            }
        }
    }
}

fn register_entry_sources(entry: &Arc<NativeEntry>, registry: &mut SourceRegistry) {
    for source in &entry.registrar.sources {
        match sources::build_plugin_source(Arc::clone(entry), PluginSourceKind::Source, source) {
            Ok(adapter) => {
                tracing::info!(plugin = %entry.plugin.name, source = %source.name, "registered plugin source");
                registry.register(Box::new(adapter));
            }
            Err(err) => {
                tracing::warn!(plugin = %entry.plugin.name, source = %source.name, %err, "invalid plugin source");
            }
        }
    }
    for probe in &entry.registrar.probes {
        let reg = kairo_plugin_api::SourceRegistration {
            name: probe.name.clone(),
            patterns: probe.patterns.clone(),
            search: false,
            fallback: false,
        };
        match sources::build_plugin_source(Arc::clone(entry), PluginSourceKind::Probe, &reg) {
            Ok(adapter) => {
                tracing::info!(plugin = %entry.plugin.name, probe = %probe.name, "registered plugin probe");
                registry.register(Box::new(adapter));
            }
            Err(err) => {
                tracing::warn!(plugin = %entry.plugin.name, probe = %probe.name, %err, "invalid plugin probe");
            }
        }
    }
}

fn capability_names(registrar: &PluginRegistrar) -> Vec<String> {
    let mut capabilities = Vec::new();
    if !registrar.sources.is_empty() {
        capabilities.push(String::from("sources"));
    }
    if !registrar.probes.is_empty() {
        capabilities.push(String::from("mediaContainerProbe"));
    }
    if !registrar.filters.is_empty() {
        capabilities.push(String::from("filters"));
    }
    if !registrar.rest_routes.is_empty() {
        capabilities.push(String::from("restRoutes"));
    }
    if !registrar.rest_interceptors.is_empty() {
        capabilities.push(String::from("restInterceptors"));
    }
    if !registrar.info_modifiers.is_empty() {
        capabilities.push(String::from("infoModifiers"));
    }
    if !registrar.player_manager_hooks.is_empty() {
        capabilities.push(String::from("playerManagerHooks"));
    }
    if !registrar.event_handlers.is_empty() {
        capabilities.push(String::from("eventHandlers"));
    }
    capabilities
}
