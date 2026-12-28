use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use reqwest::header::LOCATION;
use serde_json::Value;
use songbird::input::Input;

use super::model::{self, RedditMedia, SOURCE, USER_AGENT};
use super::router::{self, RouteKind};
use crate::common::{load_error, no_redirect_client};
use crate::config::{NoOptions, SourcesConfig};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

pub struct RedditSource {
    client: reqwest::Client,
    no_redirect: reqwest::Client,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<RedditSource> {
    let _ = cfg.provider::<NoOptions>(SOURCE)?;
    tracing::info!("reddit source ready");
    Some(RedditSource {
        client: ctx.http().clone(),
        no_redirect: no_redirect_client(ctx.timeout(), ctx.http()),
    })
}

impl RedditSource {
    async fn fetch_post(&self, sub: &str, id: &str) -> Result<Option<Value>, String> {
        for url in [
            format!("https://www.reddit.com/r/{sub}/comments/{id}/.json"),
            format!("https://api.reddit.com/api/info?id=t3_{id}"),
        ] {
            let res = self
                .client
                .get(&url)
                .header("User-Agent", USER_AGENT)
                .header("Accept", "application/json")
                .send()
                .await
                .map_err(|e| format!("Reddit API failed: {e}"))?;
            if res.status().as_u16() == 404 {
                return Ok(None);
            }
            if !res.status().is_success() {
                continue;
            }
            let Ok(json) = res.json::<Value>().await else {
                continue;
            };
            if let Some(post) = model::post_data(&json) {
                return Ok(Some(post.clone()));
            }
        }
        Err(String::from("Reddit JSON unavailable (rate limited or blocked)"))
    }

    async fn resolve_short(&self, url: &str) -> Result<Option<(String, String)>, String> {
        let res = self
            .no_redirect
            .get(url)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| format!("Reddit short URL failed: {e}"))?;
        let Some(loc) = res.headers().get(LOCATION).and_then(|v| v.to_str().ok()) else {
            return Ok(None);
        };
        Ok(match router::route(loc) {
            Some(RouteKind::Post { sub, id }) => Some((sub, id)),
            _ => None,
        })
    }
}

#[async_trait]
impl AudioSource for RedditSource {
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
        let res = match route {
            RouteKind::Post { sub, id } => self.fetch_post(&sub, &id).await.map(|p| {
                p.and_then(|post| model::parse_track(&post, &sub, &id))
                    .map_or(LoadOutcome::Empty, LoadOutcome::Track)
            }),
            RouteKind::Short(url) => match self.resolve_short(&url).await {
                Ok(Some((sub, id))) => self.fetch_post(&sub, &id).await.map(|p| {
                    p.and_then(|post| model::parse_track(&post, &sub, &id))
                        .map_or(LoadOutcome::Empty, LoadOutcome::Track)
                }),
                Ok(None) => Ok(LoadOutcome::Empty),
                Err(e) => Err(e),
            },
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved Reddit track"))?;
        let (sub, id) = info
            .identifier
            .split_once(':')
            .ok_or_else(|| String::from("invalid Reddit post identifier"))?;
        let post =
            self.fetch_post(sub, id).await?.ok_or_else(|| String::from("Reddit post not found"))?;
        match model::extract_media(&post)
            .ok_or_else(|| String::from("Reddit post contains no playable media"))?
        {
            RedditMedia::Direct(url) => Ok(ctx.http_input(&url)),
            RedditMedia::HostedVideo { dash_url, hls_url, fallback_url } => {
                if let Some(dash) = dash_url
                    && let Ok(res) =
                        self.client.get(&dash).header("User-Agent", USER_AGENT).send().await
                    && res.status().is_success()
                    && let Ok(mpd) = res.text().await
                    && let Some(audio_url) = model::extract_dash_audio_url(&mpd, &dash)
                {
                    return Ok(ctx.http_input(&audio_url));
                }
                if let Some(hls) = hls_url {
                    return Ok(ctx.vod_hls_input_with_headers(&hls, [("User-Agent", USER_AGENT)]));
                }
                Ok(ctx.http_input(&fallback_url))
            }
        }
    }
}
