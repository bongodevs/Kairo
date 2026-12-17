#![forbid(unsafe_code)]

pub mod config;
pub mod jiosaavn;

mod http;
mod local;
mod probe;
mod source;

use std::collections::HashMap;
use std::time::Duration;

use kairo_core::track::Track;
use songbird::input::Input;

pub use self::config::{AudioSourcesConfig, JioSaavnConfig, SourceConfigError, SourcesConfig};
use self::source::SourceBuilder;
pub use self::source::{AudioSource, LoadOutcome, SourceContext};

/// Registered built-in sources, with catch-all `local` and `http` last so providers match URLs first.
const BUILTIN_SOURCES: &[(&str, SourceBuilder)] =
    &[("jiosaavn", jiosaavn::build), ("local", local::build), ("http", http::build)];

/// Registry managing all active `AudioSource` backends and their shared transport context.
pub struct SourceRegistry {
    ctx: SourceContext,
    sources: Vec<Box<dyn AudioSource>>,
    by_name: HashMap<&'static str, usize>,
}

impl SourceRegistry {
    pub fn new(
        enabled: &AudioSourcesConfig,
        sources_config: &SourcesConfig,
        timeout: Duration,
    ) -> Result<Self, SourceConfigError> {
        sources_config.validate()?;
        let mut registry = Self {
            ctx: SourceContext::new(timeout),
            sources: Vec::with_capacity(BUILTIN_SOURCES.len()),
            by_name: HashMap::with_capacity(BUILTIN_SOURCES.len()),
        };
        for &(name, build) in BUILTIN_SOURCES {
            if enabled.is_enabled(name)
                && let Some(source) = build(sources_config, &registry.ctx)
            {
                registry.register(source);
            }
        }
        Ok(registry)
    }

    /// Registers or replaces an `AudioSource` at runtime, keeping `local`/`http` fallbacks last.
    pub fn register(&mut self, source: Box<dyn AudioSource>) {
        let name = source.name();
        if let Some(&idx) = self.by_name.get(name) {
            self.sources[idx] = source;
            return;
        }
        let insert_at = if matches!(name, "local" | "http") {
            self.sources.len()
        } else {
            self.sources
                .iter()
                .position(|s| matches!(s.name(), "local" | "http"))
                .unwrap_or(self.sources.len())
        };
        self.sources.insert(insert_at, source);
        self.by_name.clear();
        for (idx, src) in self.sources.iter().enumerate() {
            self.by_name.insert(src.name(), idx);
        }
    }

    #[must_use]
    pub fn source_names(&self) -> Vec<String> {
        self.sources.iter().map(|source| source.name().to_owned()).collect()
    }

    pub async fn load(&self, identifier: &str) -> LoadOutcome {
        for source in &self.sources {
            if source.can_handle(identifier) {
                return source.load(identifier, &self.ctx).await;
            }
        }
        LoadOutcome::Empty
    }

    pub async fn open_input(&self, track: &Track) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("track is unresolved"))?;
        if let Some(&idx) = self.by_name.get(info.source_name.as_str()) {
            return self.sources[idx].open(track, &self.ctx).await;
        }
        if BUILTIN_SOURCES.iter().any(|&(name, _)| name == info.source_name) {
            Err(format!("{} source is disabled", info.source_name))
        } else {
            Err(format!("unknown source: {}", info.source_name))
        }
    }
}
