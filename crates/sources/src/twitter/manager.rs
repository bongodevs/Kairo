use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use serde_json::Value;
use songbird::input::Input;

use super::model::{self, SOURCE, USER_AGENT};
use super::router;
use crate::common::load_error;
use crate::config::{NoOptions, SourcesConfig};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

enum TweetPayload {
    Fx(Value),
    Syndication(Value),
}

pub struct TwitterSource {
    client: crate::outbound::MediaClient,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<TwitterSource> {
    let _ = cfg.provider::<NoOptions>(SOURCE)?;
    tracing::info!("twitter source ready");
    Some(TwitterSource { client: ctx.http().clone() })
}

impl TwitterSource {
    async fn fetch_tweet(&self, user: &str, id: &str) -> Result<Option<TweetPayload>, String> {
        let fx_url = format!("https://api.fxtwitter.com/{user}/status/{id}");
        if let Ok(res) = self.client.get(&fx_url).header("User-Agent", USER_AGENT).send().await {
            if res.status().as_u16() == 404 {
                return Ok(None);
            }
            if res.status().is_success()
                && let Ok(val) = res.json::<Value>().await
                && let Some(tweet) = val.get("tweet").filter(|v| !v.is_null())
            {
                return Ok(Some(TweetPayload::Fx(tweet.clone())));
            }
        }

        let syn_url = format!(
            "https://cdn.syndication.twimg.com/tweet-result?id={id}&token={}",
            model::syndication_token(id)
        );
        let res = self
            .client
            .get(&syn_url)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| format!("Twitter syndication request failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(format!("Twitter lookup returned HTTP {}", res.status()));
        }
        let val: Value = res
            .json()
            .await
            .map_err(|e| format!("invalid Twitter syndication JSON: {}", e.without_url()))?;
        Ok(Some(TweetPayload::Syndication(val)))
    }
}

#[async_trait]
impl AudioSource for TwitterSource {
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
        let res = self.fetch_tweet(&route.user, &route.id).await.map(|payload| {
            let track = match payload {
                Some(TweetPayload::Fx(tweet)) => {
                    model::parse_fx_track(&tweet, &route.user, &route.id)
                }
                Some(TweetPayload::Syndication(val)) => {
                    model::parse_syndication_track(&val, &route.user, &route.id)
                }
                None => None,
            };
            track.map_or(LoadOutcome::Empty, LoadOutcome::Track)
        });
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved Twitter track"))?;
        let (user, id) = info
            .identifier
            .split_once(':')
            .ok_or_else(|| String::from("invalid Twitter track identifier"))?;
        let payload =
            self.fetch_tweet(user, id).await?.ok_or_else(|| String::from("Tweet unavailable"))?;
        let stream_url = match payload {
            TweetPayload::Fx(t) => model::extract_fx_video(&t).map(|v| v.0),
            TweetPayload::Syndication(v) => model::extract_syndication_video(&v).map(|v| v.0),
        }
        .ok_or_else(|| String::from("Tweet contains no playable video"))?;

        Ok(if stream_url.contains(".m3u8") {
            ctx.vod_hls_input(&stream_url)
        } else {
            ctx.http_input(&stream_url)
        })
    }
}
