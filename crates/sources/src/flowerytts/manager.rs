use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use songbird::input::Input;

use super::model::{self, CHAR_MAX, FloweryOptions, SOURCE};
use super::router;
use crate::common::load_error;
use crate::config::SourcesConfig;
use crate::source::{AudioSource, LoadOutcome, SourceContext};

pub struct FloweryTtsSource {
    opts: FloweryOptions,
}

pub(crate) fn build(cfg: &SourcesConfig, _ctx: &SourceContext) -> Option<FloweryTtsSource> {
    let (_common, opts) = cfg.provider::<FloweryOptions>(SOURCE)?;
    tracing::info!("flowerytts source ready");
    Some(FloweryTtsSource { opts })
}

#[async_trait]
impl AudioSource for FloweryTtsSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(identifier)
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        let Some(req) = router::parse(identifier) else {
            return LoadOutcome::Empty;
        };
        if req.text.chars().count() > CHAR_MAX {
            return load_error(
                String::from("Character limit per request exceeded"),
                ExceptionSeverity::Common,
            );
        }
        LoadOutcome::Track(model::build_tts_track(identifier.trim().to_owned(), req.text))
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved Flowery TTS track"))?;
        let parsed = router::parse(&info.identifier);
        let (text, overrides) = match parsed {
            Some(req) => (req.text, req.query),
            None => (info.title.clone(), Vec::new()),
        };
        let url = model::build_tts_url(&text, &self.opts, &overrides)?;
        Ok(ctx.http_input(&url))
    }
}
