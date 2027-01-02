#![forbid(unsafe_code)]

pub mod amazonmusic;
pub mod applemusic;
pub mod audiomack;
pub mod audius;
pub mod bandcamp;
pub mod bilibili;
pub mod config;
pub mod deezer;
pub mod flowerytts;
pub mod gaana;
pub mod getyarn;
pub mod instagram;
pub mod lyrics;
pub mod migrated;
pub mod mixcloud;
pub mod nico;
pub mod outbound;
pub mod pandora;
pub mod qobuz;
pub mod reddit;
pub mod search;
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
mod proxy;
mod source;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use kairo_core::track::Track;
use songbird::input::Input;

pub use self::config::{
    AudioSourcesConfig, LyricsConfig, NoOptions, ProviderConfig, SourceConfigError, SourcesConfig,
};
use self::lyrics::SourceLyricsHandles;
pub use self::lyrics::{AudioLyrics, LyricsLine, LyricsRegistry};
use self::migrated::{JIOSAAVN, matches_jiosaavn};
pub use self::search::{AudioSearchResult, SearchText, SearchType, SearchTypes};
pub use self::source::{AudioSource, LoadOutcome, SourceContext};

/// Registry managing all active `AudioSource` backends and their shared transport context.
pub struct SourceRegistry {
    ctx: SourceContext,
    proxies: HashMap<String, SourceContext>,
    mirrors: Vec<String>,
    sources: Vec<Arc<dyn AudioSource>>,
    by_name: HashMap<String, usize>,
    jiosaavn_enabled: bool,
    known: Vec<&'static str>,
    lyrics: LyricsRegistry,
}

impl SourceRegistry {
    fn context(&self, source: &str) -> &SourceContext {
        self.proxies.get(source).unwrap_or(&self.ctx)
    }

    pub fn new(
        enabled: &AudioSourcesConfig,
        sources_config: &SourcesConfig,
        lyrics_config: &LyricsConfig,
        timeout: Duration,
    ) -> Result<Self, SourceConfigError> {
        Self::with_media(
            enabled,
            sources_config,
            lyrics_config,
            timeout,
            &outbound::MediaConfig::default(),
        )
    }

    pub fn with_media(
        enabled: &AudioSourcesConfig,
        sources_config: &SourcesConfig,
        lyrics_config: &LyricsConfig,
        timeout: Duration,
        media: &outbound::MediaConfig,
    ) -> Result<Self, SourceConfigError> {
        let mut registry = Self {
            ctx: SourceContext::new(timeout, media)?,
            proxies: proxy::contexts(sources_config, timeout, media)?,
            mirrors: sources_config.mirrors.clone(),
            sources: Vec::new(),
            by_name: HashMap::new(),
            jiosaavn_enabled: enabled.is_enabled(JIOSAAVN)
                && sources_config
                    .extra
                    .get(JIOSAAVN)
                    .and_then(|v| v.get("enabled"))
                    .and_then(|v| v.as_bool())
                    != Some(false),
            known: Vec::new(),
            lyrics: LyricsRegistry::default(),
        };
        let handles = registry.register_sources(enabled, sources_config, lyrics_config)?;
        registry.lyrics = LyricsRegistry::build(
            lyrics_config,
            handles,
            registry.context("youtube"),
            registry.context("lrclib"),
        );
        Ok(registry)
    }

    #[must_use]
    pub fn lyrics(&self) -> &LyricsRegistry {
        &self.lyrics
    }

    pub async fn load_lyrics(&self, track: &Track, skip_track_source: bool) -> Option<AudioLyrics> {
        self.lyrics.load_lyrics(track, skip_track_source, &self.ctx).await
    }

    fn register_sources(
        &mut self,
        enabled: &AudioSourcesConfig,
        cfg: &SourcesConfig,
        lyrics_cfg: &LyricsConfig,
    ) -> Result<SourceLyricsHandles, SourceConfigError> {
        let spotify_src = (enabled.is_enabled("spotify") || lyrics_cfg.is_enabled("spotify"))
            .then(|| spotify::build(cfg, self.context("spotify")))
            .flatten()
            .map(Arc::new);
        let deezer_src = (enabled.is_enabled("deezer") || lyrics_cfg.is_enabled("deezer"))
            .then(|| deezer::build(cfg, self.context("deezer")))
            .flatten()
            .map(Arc::new);
        let yandex_src = (enabled.is_enabled("yandexmusic")
            || lyrics_cfg.is_enabled("yandexmusic"))
        .then(|| yandexmusic::build(cfg, self.context("yandexmusic")))
        .flatten()
        .map(Arc::new);
        let vk_src = (enabled.is_enabled("vkmusic") || lyrics_cfg.is_enabled("vkmusic"))
            .then(|| vkmusic::build(cfg, self.context("vkmusic")))
            .flatten()
            .map(Arc::new);

        self.mount("youtube", enabled, |ctx| youtube::build(cfg, ctx))?;
        self.mount_arc("spotify", enabled, spotify_src.clone());
        self.mount("applemusic", enabled, |ctx| applemusic::build(cfg, ctx))?;
        self.mount_arc("deezer", enabled, deezer_src.clone());
        self.mount("tidal", enabled, |ctx| tidal::build(cfg, ctx))?;
        self.mount("pandora", enabled, |ctx| Ok(pandora::build(cfg, ctx)))?;
        self.mount("amazonmusic", enabled, |ctx| Ok(amazonmusic::build(cfg, ctx)))?;
        self.mount("soundcloud", enabled, |ctx| Ok(soundcloud::build(cfg, ctx)))?;
        self.mount("qobuz", enabled, |ctx| Ok(qobuz::build(cfg, ctx)))?;
        self.mount_arc("yandexmusic", enabled, yandex_src.clone());
        self.mount_arc("vkmusic", enabled, vk_src.clone());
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
        self.mount("flowerytts", enabled, |ctx| Ok(flowerytts::build(cfg, ctx)))?;
        self.mount("getyarn", enabled, |ctx| Ok(getyarn::build(cfg, ctx)))?;
        self.mount("nico", enabled, |ctx| Ok(nico::build(cfg, ctx)))?;
        self.mount("local", enabled, |_| Ok(Some(local::LocalSource)))?;
        self.mount("http", enabled, |_| Ok(Some(http::HttpSource)))?;
        Ok(SourceLyricsHandles {
            spotify: spotify_src,
            deezer: deezer_src,
            yandexmusic: yandex_src,
            vkmusic: vk_src,
        })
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
            && let Some(source) = build(self.context(name))?
        {
            self.register_arc(Arc::new(source));
        }
        Ok(())
    }

    fn mount_arc<S: AudioSource + 'static>(
        &mut self,
        name: &'static str,
        enabled: &AudioSourcesConfig,
        source: Option<Arc<S>>,
    ) {
        if !self.known.contains(&name) {
            self.known.push(name);
        }
        if enabled.is_enabled(name)
            && let Some(src) = source
        {
            self.register_arc(src);
        }
    }

    /// Registers or replaces an `AudioSource`, placing catch-all fallbacks (`local`, `http`) last.
    pub fn register(&mut self, source: Box<dyn AudioSource>) {
        self.register_arc(Arc::from(source));
    }

    pub fn active_builtin(&self, name: &str) -> Option<Arc<dyn AudioSource>> {
        if !self.known.contains(&name) {
            return None;
        }
        self.by_name.get(name).map(|&index| self.sources[index].clone())
    }

    pub fn is_reserved(&self, name: &str) -> bool {
        matches!(name, "kairo" | JIOSAAVN)
            || self.known.contains(&name)
            || self.by_name.contains_key(name)
    }

    pub fn jiosaavn_enabled(&self) -> bool {
        self.jiosaavn_enabled
    }

    pub fn warn_unavailable_mirrors(&self) {
        let missing = match self.source_by_name(JIOSAAVN) {
            Ok(provider) if provider.mirror_providers().is_none() => return,
            Ok(_) => "JioSaavn is in mirror mode. Set mirror = false to use it as a backend.",
            Err(message) => {
                if self.jiosaavn_enabled {
                    tracing::warn!("{message} JioSaavn mirror queries will be skipped.");
                }
                return;
            }
        };
        let routes = self.sources.iter().flat_map(|s| [s.mirror_providers(), s.fallback_mirrors()]);
        if routes.flatten().flatten().chain(&self.mirrors).any(|t| matches_jiosaavn(t.trim())) {
            tracing::warn!("{missing} JioSaavn mirror queries will be skipped.");
        }
    }

    pub fn media_client(&self) -> &outbound::MediaClient {
        self.ctx.http()
    }

    pub fn jiosaavn_client(&self) -> &outbound::MediaClient {
        self.context(JIOSAAVN).http()
    }

    fn register_arc(&mut self, source: Arc<dyn AudioSource>) {
        let name = source.name();
        if let Some(&idx) = self.by_name.get(name) {
            self.sources[idx] = source;
            return;
        }
        let insert_at = if name == JIOSAAVN {
            self.by_name.get("youtube").map_or(0, |i| i + 1)
        } else if source.is_fallback() {
            self.sources.len()
        } else {
            self.sources.iter().position(|s| s.is_fallback()).unwrap_or(self.sources.len())
        };
        for index in self.by_name.values_mut() {
            if *index >= insert_at {
                *index += 1;
            }
        }
        self.by_name.insert(name.to_owned(), insert_at);
        self.sources.insert(insert_at, source);
    }

    #[must_use]
    pub fn source_names(&self) -> Vec<String> {
        self.sources.iter().map(|source| source.name().to_owned()).collect()
    }

    #[must_use]
    pub fn source_for_identifier(&self, identifier: &str) -> Option<&str> {
        if matches_jiosaavn(identifier) {
            return Some(JIOSAAVN);
        }
        self.sources.iter().find(|s| s.can_handle(identifier)).map(|s| s.name())
    }

    pub async fn load(&self, identifier: &str) -> LoadOutcome {
        let Some(name) = self.source_for_identifier(identifier) else {
            return LoadOutcome::Empty;
        };
        match self.source_by_name(name) {
            Ok(source) => source.load(identifier, self.context(name)).await,
            Err(message) => common::load_error(message, kairo_core::ExceptionSeverity::Common),
        }
    }

    pub async fn load_search(
        &self,
        query: &str,
        types: SearchTypes,
    ) -> Result<Option<AudioSearchResult>, String> {
        for source in &self.sources {
            if !source.can_handle(query) {
                continue;
            }
            if let Some(result) =
                source.load_search(query, types, self.context(source.name())).await?
            {
                let filtered = result.filter_types(types);
                return Ok((!filtered.is_empty()).then_some(filtered));
            }
        }
        Ok(None)
    }

    pub async fn open_input(&self, track: &Track) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("track is unresolved"))?;
        let source = self.source_by_name(&info.source_name)?;
        if let Some(providers) = source.mirror_providers() {
            let result = self.open_mirror(track, providers).await;
            if result.is_err() && source.direct_fallback() && mirror::preview_url(track)?.is_none()
            {
                return source.open(track, self.context(source.name())).await;
            }
            return result;
        }
        match source.open(track, self.context(source.name())).await {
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
                owner.enrich_mirror_track(&mut cloned, self.context(owner.name())).await;
                if cloned.info().is_some_and(|i| i.isrc.is_some()) {
                    enriched = Some(cloned);
                }
            }
            enriched.as_ref().and_then(Track::info).unwrap_or(raw)
        };
        let mut failed_sources: Vec<&str> = Vec::new();
        for mq in mirror::expand_mirror_queries(target, templates) {
            // A missing or delegating provider must never fall through to local or HTTP.
            let jiosaavn = matches_jiosaavn(&mq.query);
            let Some(backend) = self.sources.iter().find(|s| {
                (!jiosaavn || s.name() == JIOSAAVN)
                    && s.name() != target.source_name
                    && s.mirror_providers().is_none()
                    && !failed_sources.contains(&s.name())
                    && s.can_handle(&mq.query)
            }) else {
                continue;
            };
            let outcome = backend.load(&mq.query, self.context(backend.name())).await;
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
            let ctx = self.context(&track.info().ok_or("track is unresolved")?.source_name);
            return Ok(if url.contains(".m3u8") {
                ctx.vod_hls_input(&url)
            } else {
                ctx.http_input(&url)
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
        backend.open(&resolved, self.context(backend.name())).await
    }

    fn source_by_name(&self, name: &str) -> Result<&dyn AudioSource, String> {
        if let Some(&idx) = self.by_name.get(name) {
            return Ok(self.sources[idx].as_ref());
        }
        if name == JIOSAAVN && self.jiosaavn_enabled {
            return Err(migrated::MISSING.into());
        }
        if name == JIOSAAVN || self.known.contains(&name) {
            Err(format!("{name} source is disabled"))
        } else {
            Err(format!("unknown source: {name}"))
        }
    }
}
