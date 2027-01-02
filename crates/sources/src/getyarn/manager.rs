use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use songbird::input::Input;

use super::model::{self, SOURCE, USER_AGENT};
use super::router;
use crate::common::load_error;
use crate::config::{NoOptions, SourcesConfig};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

pub struct GetyarnSource {
    client: crate::outbound::MediaClient,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<GetyarnSource> {
    let _ = cfg.provider::<NoOptions>(SOURCE)?;
    tracing::info!("getyarn source ready");
    Some(GetyarnSource { client: ctx.http().clone() })
}

impl GetyarnSource {
    async fn fetch_clip_html(&self, id: &str) -> Result<Option<String>, String> {
        let url = format!("https://getyarn.io/yarn-clip/{id}");
        let res = self
            .client
            .get(&url)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| format!("Getyarn request failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(format!("Getyarn returned HTTP {}", res.status()));
        }
        res.text()
            .await
            .map(Some)
            .map_err(|e| format!("Getyarn HTML read failed: {}", e.without_url()))
    }
}

#[async_trait]
impl AudioSource for GetyarnSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(identifier)
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        let Some(id) = router::clip_id(identifier) else {
            return LoadOutcome::Empty;
        };
        self.fetch_clip_html(&id)
            .await
            .map(|html| html.and_then(|body| model::parse_track(&body, &id)))
            .map(|track| track.map_or(LoadOutcome::Empty, LoadOutcome::Track))
            .unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved Getyarn track"))?;
        let id = info
            .uri
            .as_deref()
            .and_then(router::clip_id)
            .unwrap_or_else(|| info.identifier.clone());
        let html = self
            .fetch_clip_html(&id)
            .await?
            .ok_or_else(|| String::from("Getyarn clip unavailable"))?;
        let video_url = model::extract_video_url(&html)
            .ok_or_else(|| String::from("Getyarn clip has no playable video URL"))?;
        Ok(ctx.http_input(&video_url))
    }
}
