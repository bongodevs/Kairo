use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use songbird::input::Input;

use super::model::{self, SOURCE, USER_AGENT};
use super::router;
use crate::common::load_error;
use crate::config::{NoOptions, SourcesConfig};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

pub struct TelegramSource {
    client: crate::outbound::MediaClient,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<TelegramSource> {
    let _ = cfg.provider::<NoOptions>(SOURCE)?;
    tracing::info!("telegram source ready");
    Some(TelegramSource { client: ctx.http().clone() })
}

impl TelegramSource {
    async fn fetch_embed(&self, channel: &str, msg_id: &str) -> Result<Option<String>, String> {
        let url = format!("https://t.me/{channel}/{msg_id}?embed=1&mode=tme");
        let res = self
            .client
            .get(&url)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| format!("Telegram request failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(format!("Telegram returned HTTP {}", res.status()));
        }
        let html = res
            .text()
            .await
            .map_err(|e| format!("Telegram HTML read failed: {}", e.without_url()))?;
        if html.contains("tgme_widget_message_error") {
            return Ok(None);
        }
        Ok(Some(html))
    }
}

#[async_trait]
impl AudioSource for TelegramSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(identifier)
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        let Some(route) = router::route(identifier) else {
            return LoadOutcome::Empty;
        };
        let res = self.fetch_embed(&route.channel, &route.msg_id).await.map(|html| {
            html.and_then(|body| model::parse_track(&body, &route.channel, &route.msg_id))
                .map_or(LoadOutcome::Empty, LoadOutcome::Track)
        });
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved Telegram track"))?;
        let (channel, msg_id) = info
            .identifier
            .split_once('/')
            .ok_or_else(|| String::from("invalid Telegram post identifier"))?;
        let html = self
            .fetch_embed(channel, msg_id)
            .await?
            .ok_or_else(|| String::from("Telegram post unavailable"))?;
        let url = model::extract_media_url(&html)
            .ok_or_else(|| String::from("Telegram post has no direct playable media"))?;
        Ok(ctx.http_input(&url))
    }
}
