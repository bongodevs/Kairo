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

#[cfg(test)]
mod tests {
    use async_trait::async_trait;
    use kairo_core::track::{TrackBuilder, TrackInfo};
    use kairo_core::{Millis, SourceReference};

    use super::*;

    struct CustomMockSource;

    #[async_trait]
    impl AudioSource for CustomMockSource {
        fn name(&self) -> &'static str {
            "mocksrc"
        }

        fn can_handle(&self, identifier: &str) -> bool {
            identifier.starts_with("https://mock.test/") || identifier.starts_with("mock:")
        }

        async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
            let info = TrackInfo {
                identifier: identifier.to_owned(),
                is_seekable: true,
                author: String::from("Tester"),
                length: Some(Millis::new(10_000)),
                is_stream: false,
                title: String::from("Mock Track"),
                uri: Some(identifier.to_owned()),
                source_name: String::from(self.name()),
                artwork_url: None,
                isrc: None,
            };
            LoadOutcome::Track(
                TrackBuilder::new(SourceReference::with_title(identifier, "Mock Track"), info)
                    .build(),
            )
        }

        async fn open(&self, _track: &Track, _ctx: &SourceContext) -> Result<Input, String> {
            Err(String::from("mock opened"))
        }
    }

    fn block_on<F: std::future::Future>(fut: F) -> F::Output {
        let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
        let mut fut = std::pin::pin!(fut);
        loop {
            if let std::task::Poll::Ready(out) = fut.as_mut().poll(&mut cx) {
                return out;
            }
        }
    }

    #[test]
    fn custom_https_source_takes_priority_over_catch_all_http() {
        let mut codecs = TrackCodecs::new();
        let mut registry = SourceRegistry::new(
            &AudioSourcesConfig::default(),
            &SourcesConfig::default(),
            Duration::from_secs(2),
            &mut codecs,
        )
        .unwrap();
        registry.register(Box::new(CustomMockSource), &mut codecs);

        assert_eq!(registry.source_names(), vec!["http", "jiosaavn", "mocksrc"]);
        let LoadOutcome::Track(track) = block_on(registry.load("https://mock.test/song/1")) else {
            panic!("expected custom source match over catch-all http");
        };
        assert_eq!(track.info().unwrap().source_name, "mocksrc");
        let Err(err) = block_on(registry.open_input(&track)) else {
            panic!("expected mock error");
        };
        assert_eq!(err, "mock opened");
    }
}
