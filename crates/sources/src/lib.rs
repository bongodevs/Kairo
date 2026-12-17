#![forbid(unsafe_code)]

pub mod config;
pub mod jiosaavn;
pub mod spotify;

mod http;
mod local;
pub mod mirror;
mod probe;
mod source;

use std::collections::HashMap;
use std::time::Duration;

use kairo_core::track::Track;
use songbird::input::Input;

pub use self::config::{
    AudioSourcesConfig, JioSaavnConfig, SourceConfigError, SourcesConfig, SpotifyConfig,
};
use self::source::SourceBuilder;
pub use self::source::{AudioSource, LoadOutcome, SourceContext};

/// Registered built-in sources, with catch-all `local` and `http` last so providers match URLs first.
const BUILTIN_SOURCES: &[(&str, SourceBuilder)] = &[
    ("jiosaavn", jiosaavn::build),
    ("spotify", spotify::build),
    ("local", local::build),
    ("http", http::build),
];

/// Registry managing all active `AudioSource` backends and their shared transport context.
pub struct SourceRegistry {
    ctx: SourceContext,
    mirrors: Vec<String>,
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
            mirrors: sources_config.mirrors.clone(),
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
        let source = self.source_by_name(&info.source_name)?;
        if let Some(providers) = source.mirror_providers() {
            return self.open_mirror(track, providers).await;
        }
        source.open(track, &self.ctx).await
    }

    /// Resolves a non-playable metadata track to a concrete track from the first matching mirror.
    pub async fn resolve_mirror(
        &self,
        track: &Track,
        providers: &[String],
    ) -> Result<Track, String> {
        let target = track.info().ok_or_else(|| String::from("track is unresolved"))?;
        let templates = if providers.is_empty() { &self.mirrors } else { providers };
        for query in mirror::expand_queries(target, templates) {
            let Some(backend) = self.sources.iter().find(|s| {
                s.name() != target.source_name
                    && s.mirror_providers().is_none()
                    && s.can_handle(&query)
            }) else {
                continue;
            };
            let outcome = backend.load(&query, &self.ctx).await;
            if let LoadOutcome::Error { message, .. } = &outcome {
                tracing::debug!(source = backend.name(), %query, err = %message, "mirror lookup failed");
                continue;
            }
            if let Some(resolved) = mirror::pick_candidate(target, outcome, &target.source_name) {
                return Ok(resolved);
            }
        }
        Err(format!("no playable mirror found for {} - {}", target.title, target.author))
    }

    /// Opens either the track's `previewUrl` or the best resolved mirror backend input.
    pub async fn open_mirror(&self, track: &Track, providers: &[String]) -> Result<Input, String> {
        if let Some(url) = mirror::preview_url(track)? {
            return Ok(self.ctx.http_input(&url));
        }
        let resolved = self.resolve_mirror(track, providers).await?;
        let info =
            resolved.info().ok_or_else(|| String::from("resolved mirror track has no info"))?;
        let backend = self.source_by_name(&info.source_name)?;
        if backend.mirror_providers().is_some() {
            return Err(format!("mirror target {} cannot delegate playback", info.source_name));
        }
        tracing::debug!(source = info.source_name, title = info.title, "opened mirrored track");
        backend.open(&resolved, &self.ctx).await
    }

    fn source_by_name(&self, name: &str) -> Result<&dyn AudioSource, String> {
        if let Some(&idx) = self.by_name.get(name) {
            return Ok(self.sources[idx].as_ref());
        }
        if BUILTIN_SOURCES.iter().any(|&(known, _)| known == name) {
            Err(format!("{name} source is disabled"))
        } else {
            Err(format!("unknown source: {name}"))
        }
    }
}
