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
use kairo_core::track::codec::TrackCodecs;
use songbird::input::Input;

pub use self::config::{AudioSourcesConfig, JioSaavnConfig, SourceConfigError, SourcesConfig};
use self::source::SourceBuilder;
pub use self::source::{AudioSource, LoadOutcome, SourceContext};

/// Registered built-in sources. Add new providers here to wire them automatically.
const BUILTIN_SOURCES: &[(&str, SourceBuilder)] =
    &[("http", http::build), ("local", local::build), ("jiosaavn", jiosaavn::build)];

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
        codecs: &mut TrackCodecs,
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
                registry.register(source, codecs);
            }
        }
        Ok(registry)
    }

    /// Registers or replaces a custom `AudioSource` at runtime (useful for extensions and tests).
    pub fn register(&mut self, source: Box<dyn AudioSource>, codecs: &mut TrackCodecs) {
        source.register_codec(codecs);
        let name = source.name();
        if let Some(&idx) = self.by_name.get(name) {
            self.sources[idx] = source;
        } else {
            self.by_name.insert(name, self.sources.len());
            self.sources.push(source);
        }
    }

    #[must_use]
    pub fn source_names(&self) -> Vec<String> {
        self.sources.iter().map(|source| source.name().to_owned()).collect()
    }

    pub async fn load(&self, identifier: &str) -> LoadOutcome {
        // Specific providers run first so catch-all HTTP/local handlers cannot shadow URLs.
        for catch_all in [false, true] {
            if let Some(source) = self
                .sources
                .iter()
                .find(|s| s.is_catch_all() == catch_all && s.can_handle(identifier))
            {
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
