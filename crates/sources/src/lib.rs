#![forbid(unsafe_code)]

pub mod amazonmusic;
pub mod applemusic;
pub mod audiomack;
pub mod audius;
pub mod bandcamp;
pub mod bilibili;
pub mod config;
pub mod deezer;
pub mod gaana;
pub mod instagram;
pub mod jiosaavn;
pub mod mixcloud;
pub mod pandora;
pub mod qobuz;
pub mod reddit;
pub mod soundcloud;
pub mod spotify;
pub mod telegram;
pub mod tidal;
pub mod tiktok;
pub mod twitch;
pub mod twitter;
pub mod vimeo;
pub mod vkmusic;
pub mod yandexmusic;
pub mod youtube;

mod common;
mod hls;
mod http;
mod keys_api;
mod local;
pub mod mirror;
mod probe;
mod source;

use std::collections::HashMap;
use std::time::Duration;

use kairo_core::track::Track;
use songbird::input::Input;

pub use self::config::{
    AudioSourcesConfig, NoOptions, ProviderConfig, SourceConfigError, SourcesConfig,
};
pub use self::source::{AudioSource, LoadOutcome, SourceContext};

/// Registry managing all active `AudioSource` backends and their shared transport context.
pub struct SourceRegistry {
    ctx: SourceContext,
    mirrors: Vec<String>,
    sources: Vec<Box<dyn AudioSource>>,
    by_name: HashMap<&'static str, usize>,
    known: Vec<&'static str>,
}

impl SourceRegistry {
    pub fn new(
        enabled: &AudioSourcesConfig,
        sources_config: &SourcesConfig,
        timeout: Duration,
    ) -> Result<Self, SourceConfigError> {
        let mut registry = Self {
            ctx: SourceContext::new(timeout),
            mirrors: sources_config.mirrors.clone(),
            sources: Vec::new(),
            by_name: HashMap::new(),
            known: Vec::new(),
        };
        registry.register_sources(enabled, sources_config)?;
        Ok(registry)
    }

    fn register_sources(
        &mut self,
        enabled: &AudioSourcesConfig,
        cfg: &SourcesConfig,
    ) -> Result<(), SourceConfigError> {
        self.mount("youtube", enabled, |ctx| youtube::build(cfg, ctx))?;
        self.mount("jiosaavn", enabled, |ctx| jiosaavn::build(cfg, ctx))?;
        self.mount("spotify", enabled, |ctx| Ok(spotify::build(cfg, ctx)))?;
        self.mount("applemusic", enabled, |ctx| applemusic::build(cfg, ctx))?;
        self.mount("deezer", enabled, |ctx| Ok(deezer::build(cfg, ctx)))?;
        self.mount("tidal", enabled, |ctx| tidal::build(cfg, ctx))?;
        self.mount("pandora", enabled, |ctx| Ok(pandora::build(cfg, ctx)))?;
        self.mount("amazonmusic", enabled, |ctx| Ok(amazonmusic::build(cfg, ctx)))?;
        self.mount("soundcloud", enabled, |ctx| Ok(soundcloud::build(cfg, ctx)))?;
        self.mount("qobuz", enabled, |ctx| Ok(qobuz::build(cfg, ctx)))?;
        self.mount("yandexmusic", enabled, |ctx| Ok(yandexmusic::build(cfg, ctx)))?;
        self.mount("vkmusic", enabled, |ctx| Ok(vkmusic::build(cfg, ctx)))?;
        self.mount("bandcamp", enabled, |ctx| Ok(bandcamp::build(cfg, ctx)))?;
        self.mount("audiomack", enabled, |ctx| Ok(audiomack::build(cfg, ctx)))?;
        self.mount("audius", enabled, |ctx| Ok(audius::build(cfg, ctx)))?;
        self.mount("mixcloud", enabled, |ctx| Ok(mixcloud::build(cfg, ctx)))?;
        self.mount("twitch", enabled, |ctx| Ok(twitch::build(cfg, ctx)))?;
        self.mount("bilibili", enabled, |ctx| Ok(bilibili::build(cfg, ctx)))?;
        self.mount("tiktok", enabled, |ctx| Ok(tiktok::build(cfg, ctx)))?;
        self.mount("instagram", enabled, |ctx| Ok(instagram::build(cfg, ctx)))?;
        self.mount("reddit", enabled, |ctx| Ok(reddit::build(cfg, ctx)))?;
        self.mount("twitter", enabled, |ctx| Ok(twitter::build(cfg, ctx)))?;
        self.mount("vimeo", enabled, |ctx| Ok(vimeo::build(cfg, ctx)))?;
        self.mount("telegram", enabled, |ctx| Ok(telegram::build(cfg, ctx)))?;
        self.mount("gaana", enabled, |ctx| gaana::build(cfg, ctx))?;
        self.mount("local", enabled, |_| Ok(Some(local::LocalSource)))?;
        self.mount("http", enabled, |_| Ok(Some(http::HttpSource)))?;
        Ok(())
    }

    fn mount<S: AudioSource + 'static>(
        &mut self,
        name: &'static str,
        enabled: &AudioSourcesConfig,
        build: impl FnOnce(&SourceContext) -> Result<Option<S>, SourceConfigError>,
    ) -> Result<(), SourceConfigError> {
        if !self.known.contains(&name) {
            self.known.push(name);
        }
        if enabled.is_enabled(name)
            && let Some(source) = build(&self.ctx)?
        {
            self.register(Box::new(source));
        }
        Ok(())
    }

    /// Registers or replaces an `AudioSource`, placing catch-all fallbacks (`local`, `http`) last.
    pub fn register(&mut self, source: Box<dyn AudioSource>) {
        let name = source.name();
        if let Some(&idx) = self.by_name.get(name) {
            self.sources[idx] = source;
            return;
        }
        let insert_at = if source.is_fallback() {
            self.sources.len()
        } else {
            self.sources.iter().position(|s| s.is_fallback()).unwrap_or(self.sources.len())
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
        match source.open(track, &self.ctx).await {
            Ok(input) => Ok(input),
            Err(err) => {
                if let Some(providers) = source.fallback_mirrors() {
                    tracing::warn!(
                        source = info.source_name,
                        title = %info.title,
                        err = %err,
                        "direct playback failed, falling back to mirror"
                    );
                    return self.open_mirror(track, providers).await;
                }
                Err(err)
            }
        }
    }

    /// Resolves a non-playable metadata track to a concrete track from the first matching mirror.
    pub async fn resolve_mirror(
        &self,
        track: &Track,
        providers: &[String],
    ) -> Result<Track, String> {
        let templates = if providers.is_empty() { &self.mirrors } else { providers };
        let mut enriched = None;
        let target = {
            let raw = track.info().ok_or_else(|| String::from("track is unresolved"))?;
            if raw.isrc.is_none()
                && templates.iter().any(|t| t.contains("%ISRC%"))
                && let Ok(owner) = self.source_by_name(&raw.source_name)
            {
                let mut cloned = track.make_clone();
                owner.enrich_mirror_track(&mut cloned, &self.ctx).await;
                if cloned.info().is_some_and(|i| i.isrc.is_some()) {
                    enriched = Some(cloned);
                }
            }
            enriched.as_ref().and_then(Track::info).unwrap_or(raw)
        };
        let mut failed_sources: Vec<&'static str> = Vec::new();
        for mq in mirror::expand_mirror_queries(target, templates) {
            let Some(backend) = self.sources.iter().find(|s| {
                s.name() != target.source_name
                    && s.mirror_providers().is_none()
                    && !failed_sources.contains(&s.name())
                    && s.can_handle(&mq.query)
            }) else {
                continue;
            };
            let outcome = backend.load(&mq.query, &self.ctx).await;
            if let LoadOutcome::Error { message, .. } = &outcome {
                tracing::debug!(source = backend.name(), query = %mq.query, err = %message, "mirror lookup failed");
                failed_sources.push(backend.name());
                continue;
            }
            if let Some(resolved) =
                mirror::pick_candidate(target, outcome, &target.source_name, mq.isrc)
            {
                return Ok(resolved);
            }
            tracing::debug!(
                source = backend.name(),
                query = %mq.query,
                title = %target.title,
                author = %target.author,
                "mirror candidate validation found no matching track"
            );
        }
        Err(format!("no playable mirror found for {} - {}", target.title, target.author))
    }

    /// Opens either the track's `previewUrl` or the best resolved mirror backend input.
    pub async fn open_mirror(&self, track: &Track, providers: &[String]) -> Result<Input, String> {
        if let Some(url) = mirror::preview_url(track)? {
            return Ok(if url.contains(".m3u8") {
                self.ctx.vod_hls_input(&url)
            } else {
                self.ctx.http_input(&url)
            });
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
        if self.known.contains(&name) {
            Err(format!("{name} source is disabled"))
        } else {
            Err(format!("unknown source: {name}"))
        }
    }
}
