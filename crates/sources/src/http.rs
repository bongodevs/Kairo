use async_trait::async_trait;
use kairo_core::track::Track;
use songbird::input::Input;

use crate::config::SourcesConfig;
use crate::source::{AudioSource, LoadOutcome, SourceContext};

pub(crate) struct HttpSource;

pub(crate) fn build(_: &SourcesConfig, _: &SourceContext) -> Option<Box<dyn AudioSource>> {
    Some(Box::new(HttpSource))
}

#[async_trait]
impl AudioSource for HttpSource {
    fn name(&self) -> &'static str {
        "http"
    }

    fn is_catch_all(&self) -> bool {
        true
    }

    fn can_handle(&self, identifier: &str) -> bool {
        identifier.starts_with("http://") || identifier.starts_with("https://")
    }

    async fn load(&self, identifier: &str, ctx: &SourceContext) -> LoadOutcome {
        ctx.probe_http(identifier, self.name()).await
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("track is unresolved"))?;
        Ok(ctx.http_input(info.uri.as_deref().unwrap_or(&info.identifier)))
    }
}
