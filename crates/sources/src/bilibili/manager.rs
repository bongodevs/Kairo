use std::sync::Mutex;

use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use reqwest::header::LOCATION;
use serde_json::Value;
use songbird::input::Input;

use super::model::{self, SOURCE, USER_AGENT};
use super::router::{self, RouteKind, VideoId};
use crate::common::load_error;
use crate::config::{NoOptions, SourcesConfig};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const API_BASE: &str = "https://api.bilibili.com";
const REFERER: &str = "https://www.bilibili.com/";

pub struct BilibiliSource {
    client: crate::outbound::MediaClient,
    no_redirect: crate::outbound::MediaClient,
    cookie: Mutex<Option<String>>,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<BilibiliSource> {
    let _ = cfg.provider::<NoOptions>(SOURCE)?;
    tracing::info!("bilibili source ready");
    Some(BilibiliSource {
        client: ctx.http().clone(),
        no_redirect: ctx.no_redirect.clone(),
        cookie: Mutex::new(None),
    })
}

impl BilibiliSource {
    async fn buvid_cookie(&self, force: bool) -> Option<String> {
        if !force {
            let guard = self.cookie.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(c) = guard.as_ref() {
                return Some(c.clone());
            }
        }
        let res = self
            .client
            .get(format!("{API_BASE}/x/frontend/finger/spi"))
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .ok()?;
        let val: Value = res.json().await.ok()?;
        let b3 = val.pointer("/data/b_3").and_then(Value::as_str).unwrap_or("");
        let b4 = val.pointer("/data/b_4").and_then(Value::as_str).unwrap_or("");
        if b3.is_empty() && b4.is_empty() {
            return None;
        }
        let cookie = format!("buvid3={b3}; buvid4={b4}");
        *self.cookie.lock().unwrap_or_else(|e| e.into_inner()) = Some(cookie.clone());
        Some(cookie)
    }

    async fn api_get(&self, path: &str) -> Result<Option<Value>, String> {
        for attempt in 0..2 {
            let cookie = self.buvid_cookie(attempt > 0).await;
            let mut req = self
                .client
                .get(format!("{API_BASE}{path}"))
                .header("User-Agent", USER_AGENT)
                .header("Referer", REFERER)
                .header("Accept", "application/json");
            if let Some(ref hdr) = cookie {
                req = req.header("Cookie", hdr);
            }
            let res = req.send().await.map_err(|e| format!("Bilibili API failed: {e}"))?;
            let status = res.status().as_u16();
            if status == 412 && attempt == 0 {
                continue;
            }
            if status == 404 {
                return Ok(None);
            }
            if !res.status().is_success() {
                return Err(format!("Bilibili API returned HTTP {}", res.status()));
            }
            let body: Value = res
                .json()
                .await
                .map_err(|e| format!("invalid Bilibili JSON: {}", e.without_url()))?;
            let code = body.get("code").and_then(Value::as_i64).unwrap_or(-1);
            if matches!(code, -404 | 62002 | 62004) {
                return Ok(None);
            }
            if code != 0 {
                let msg = body.get("message").and_then(Value::as_str).unwrap_or("unknown error");
                return Err(format!("Bilibili API error {code}: {msg}"));
            }
            return Ok(body.get("data").filter(|v| !v.is_null()).cloned());
        }
        Err(String::from("Bilibili API rejected requests with HTTP 412"))
    }

    async fn resolve_short(&self, url: &str) -> Result<Option<String>, String> {
        let res = self
            .no_redirect
            .get(url)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| format!("Bilibili short URL failed: {e}"))?;
        Ok(res.headers().get(LOCATION).and_then(|v| v.to_str().ok()).map(str::to_owned))
    }

    async fn load_video(&self, id: &VideoId, page: Option<usize>) -> Result<LoadOutcome, String> {
        let query = match id {
            VideoId::Bvid(bv) => format!("/x/web-interface/view?bvid={bv}"),
            VideoId::Aid(av) => format!("/x/web-interface/view?aid={av}"),
        };
        let Some(data) = self.api_get(&query).await? else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::parse_track(&data, page)?.map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier) else {
            return LoadOutcome::Empty;
        };
        let res = match route {
            RouteKind::Short(url) => match self.resolve_short(&url).await {
                Ok(Some(resolved)) => match router::route(&resolved) {
                    Some(RouteKind::Video { id, page }) => self.load_video(&id, page).await,
                    _ => Ok(LoadOutcome::Empty),
                },
                Ok(None) => Ok(LoadOutcome::Empty),
                Err(e) => Err(e),
            },
            RouteKind::Video { id, page } => self.load_video(&id, page).await,
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

#[async_trait]
impl AudioSource for BilibiliSource {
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
        let info = track.info().ok_or_else(|| String::from("unresolved Bilibili track"))?;
        let (vid, cid) = info
            .identifier
            .split_once(':')
            .ok_or_else(|| String::from("invalid Bilibili track identifier"))?;
        let param =
            if vid.starts_with("BV") { format!("bvid={vid}") } else { format!("avid={vid}") };
        let data = self
            .api_get(&format!("/x/player/playurl?{param}&cid={cid}&fnval=16"))
            .await?
            .ok_or_else(|| String::from("Bilibili playback data unavailable"))?;
        let url = model::extract_stream_url(&data)
            .ok_or_else(|| String::from("Bilibili returned no audio/video stream URL"))?;
        Ok(ctx.http_input_with_headers(
            &url,
            vec![
                (String::from("Referer"), String::from(REFERER)),
                (String::from("User-Agent"), String::from(USER_AGENT)),
            ],
        ))
    }
}
