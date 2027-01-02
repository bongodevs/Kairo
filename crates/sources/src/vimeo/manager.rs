use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use serde_json::Value;
use songbird::input::Input;

use super::model::{self, SOURCE, VimeoPlayback};
use super::router;
use crate::common::load_error;
use crate::config::{NoOptions, SourcesConfig};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

pub struct VimeoSource {
    client: crate::outbound::MediaClient,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<VimeoSource> {
    let _ = cfg.provider::<NoOptions>(SOURCE)?;
    tracing::info!("vimeo source ready");
    Some(VimeoSource { client: ctx.http().clone() })
}

impl VimeoSource {
    async fn fetch_viewer_jwt(&self) -> Option<String> {
        let res = self.client.get("https://vimeo.com/_next/viewer").send().await.ok()?;
        if !res.status().is_success() {
            return None;
        }
        let json: Value = res.json().await.ok()?;
        json.get("jwt").and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
    }

    async fn fetch_api_video(&self, id: &str) -> Result<Option<Value>, String> {
        let Some(jwt) = self.fetch_viewer_jwt().await else {
            return Ok(None);
        };
        let url = format!(
            "https://api.vimeo.com/videos/{id}?fields=config_url,name,uploader.name,duration,pictures"
        );
        let res = self
            .client
            .get(&url)
            .header("Authorization", format!("jwt {jwt}"))
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| format!("Vimeo API request failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Ok(None);
        }
        res.json::<Value>()
            .await
            .map(Some)
            .map_err(|e| format!("invalid Vimeo JSON: {}", e.without_url()))
    }

    async fn fetch_player_config(&self, config_url: &str) -> Result<Option<Value>, String> {
        let res = self
            .client
            .get(config_url)
            .header("Referer", "https://vimeo.com/")
            .send()
            .await
            .map_err(|e| format!("Vimeo player config failed: {e}"))?;
        if matches!(res.status().as_u16(), 403 | 404) {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(format!("Vimeo player config returned HTTP {}", res.status()));
        }
        res.json::<Value>()
            .await
            .map(Some)
            .map_err(|e| format!("invalid Vimeo config JSON: {}", e.without_url()))
    }

    async fn load_video(&self, id: &str, hash: Option<&str>) -> Result<LoadOutcome, String> {
        let fallback_cfg = match hash {
            Some(h) => format!("https://player.vimeo.com/video/{id}/config?h={h}"),
            None => format!("https://player.vimeo.com/video/{id}/config"),
        };
        if let Some(cfg) = self.fetch_player_config(&fallback_cfg).await? {
            return Ok(
                model::parse_config_track(id, &cfg).map_or(LoadOutcome::Empty, LoadOutcome::Track)
            );
        }
        if let Some(api_data) = self.fetch_api_video(id).await? {
            return Ok(model::parse_api_track(id, &api_data)
                .map_or(LoadOutcome::Empty, LoadOutcome::Track));
        }
        Ok(LoadOutcome::Empty)
    }
}

#[async_trait]
impl AudioSource for VimeoSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(identifier)
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        let Some((id, hash)) = router::video_id(identifier) else {
            return LoadOutcome::Empty;
        };
        self.load_video(&id, hash.as_deref())
            .await
            .unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved Vimeo track"))?;
        let config_url = self
            .fetch_api_video(&info.identifier)
            .await?
            .and_then(|d| d.get("config_url").and_then(Value::as_str).map(str::to_owned))
            .unwrap_or_else(|| {
                format!("https://player.vimeo.com/video/{}/config", info.identifier)
            });
        let cfg = self
            .fetch_player_config(&config_url)
            .await?
            .ok_or_else(|| String::from("Vimeo video playback config unavailable"))?;
        match model::extract_playback(&cfg)
            .ok_or_else(|| String::from("Vimeo video has no supported stream format"))?
        {
            VimeoPlayback::Progressive(url) => Ok(ctx.http_input(&url)),
            VimeoPlayback::Hls(master_url) => {
                if let Ok(res) = self.client.get(&master_url).send().await
                    && res.status().is_success()
                    && let Ok(m3u8) = res.text().await
                    && let Some(audio_url) = model::extract_hls_audio_url(&m3u8, &master_url)
                {
                    return Ok(ctx.vod_hls_input(&audio_url));
                }
                Ok(ctx.vod_hls_input(&master_url))
            }
        }
    }
}
