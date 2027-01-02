use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use reqwest::header::{COOKIE, LOCATION, SET_COOKIE};
use songbird::input::Input;

use super::model::{self, SOURCE, USER_AGENT};
use super::router::{self, RouteKind};
use crate::common::load_error;
use crate::config::{NoOptions, SourcesConfig};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

pub struct TikTokSource {
    client: crate::outbound::MediaClient,
    no_redirect: crate::outbound::MediaClient,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<TikTokSource> {
    let _ = cfg.provider::<NoOptions>(SOURCE)?;
    tracing::info!("tiktok source ready");
    Some(TikTokSource { client: ctx.http().clone(), no_redirect: ctx.no_redirect.clone() })
}

impl TikTokSource {
    async fn fetch_video(&self, url: &str) -> Result<(String, String), String> {
        let res = self
            .client
            .get(url)
            .header("User-Agent", USER_AGENT)
            .header("Accept-Language", "en-US,en;q=0.9")
            .send()
            .await
            .map_err(|e| format!("TikTok request failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Err(String::from("TikTok video not found"));
        }
        if !res.status().is_success() {
            return Err(format!("TikTok returned HTTP {}", res.status()));
        }
        let cookie = res
            .headers()
            .get_all(SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|s| s.split(';').next())
            .map(str::trim)
            .collect::<Vec<_>>()
            .join("; ");
        let html = res
            .text()
            .await
            .map_err(|e| format!("TikTok HTML read failed: {}", e.without_url()))?;
        Ok((html, cookie))
    }

    async fn resolve_short(&self, url: &str) -> Result<Option<String>, String> {
        let res = self
            .no_redirect
            .get(url)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| format!("TikTok short link failed: {e}"))?;
        Ok(res.headers().get(LOCATION).and_then(|v| v.to_str().ok()).map(str::to_owned))
    }

    async fn load_url(&self, url: &str) -> Result<LoadOutcome, String> {
        let (html, _) = self.fetch_video(url).await?;
        let Some(item) = model::extract_item_struct(&html)? else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::parse_track(&item, url).map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier) else {
            return LoadOutcome::Empty;
        };
        let res = match route {
            RouteKind::Short(url) => match self.resolve_short(&url).await {
                Ok(Some(resolved)) => match router::route(&resolved) {
                    Some(RouteKind::Video(clean)) => self.load_url(&clean).await,
                    _ => Ok(LoadOutcome::Empty),
                },
                Ok(None) => Ok(LoadOutcome::Empty),
                Err(e) => Err(e),
            },
            RouteKind::Video(url) => self.load_url(&url).await,
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

#[async_trait]
impl AudioSource for TikTokSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(identifier)
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        self.resolve(identifier).await
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved TikTok track"))?;
        let (html, cookie) = self.fetch_video(&info.identifier).await?;
        let item = model::extract_item_struct(&html)?
            .ok_or_else(|| String::from("TikTok video metadata missing"))?;
        let stream_url = model::extract_stream_url(&item)
            .ok_or_else(|| String::from("TikTok video has no playable stream URL"))?;
        let mut headers = vec![
            (String::from("Referer"), String::from("https://www.tiktok.com/")),
            (String::from("User-Agent"), String::from(USER_AGENT)),
        ];
        if !cookie.is_empty() {
            headers.push((COOKIE.as_str().to_owned(), cookie));
        }
        Ok(ctx.http_input_with_headers(&stream_url, headers))
    }
}
