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

const IG_APP_ID: &str = "936619743392459";
const GRAPHQL_DOC_ID: &str = "10015901848480474";

pub struct InstagramSource {
    client: crate::outbound::MediaClient,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<InstagramSource> {
    let _ = cfg.provider::<NoOptions>(SOURCE)?;
    tracing::info!("instagram source ready");
    Some(InstagramSource { client: ctx.http().clone() })
}

impl InstagramSource {
    async fn fetch_media(&self, kind: &str, code: &str) -> Result<Option<Value>, String> {
        let embed_url = format!("https://www.instagram.com/{kind}/{code}/embed/captioned/");
        let res = self
            .client
            .get(&embed_url)
            .header("User-Agent", USER_AGENT)
            .header("Accept-Language", "en-US,en;q=0.9")
            .send()
            .await
            .map_err(|e| format!("Instagram embed request failed: {e}"))?;
        if res.status().is_success() {
            let html = res
                .text()
                .await
                .map_err(|e| format!("Instagram embed read failed: {}", e.without_url()))?;
            if let Some(media) = model::extract_embed_media(&html) {
                return Ok(Some(media));
            }
        }

        let variables = serde_json::json!({ "shortcode": code }).to_string();
        let gql = self
            .client
            .post("https://www.instagram.com/graphql/query")
            .header("User-Agent", USER_AGENT)
            .header("X-IG-App-ID", IG_APP_ID)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(format!(
                "variables={}&doc_id={GRAPHQL_DOC_ID}",
                crate::common::encode_uri_component(&variables)
            ))
            .send()
            .await
            .map_err(|e| format!("Instagram GraphQL failed: {e}"))?;
        if matches!(gql.status().as_u16(), 401 | 403 | 404) {
            return Ok(None);
        }
        if !gql.status().is_success() {
            return Err(format!("Instagram GraphQL returned HTTP {}", gql.status()));
        }
        let body: Value = gql
            .json()
            .await
            .map_err(|e| format!("invalid Instagram GraphQL JSON: {}", e.without_url()))?;
        Ok(body.pointer("/data/xdt_shortcode_media").filter(|v| !v.is_null()).cloned())
    }

    async fn load_media(&self, kind: &str, code: &str) -> Result<LoadOutcome, String> {
        let Some(media) = self.fetch_media(kind, code).await? else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::parse_track(&media, kind, code).map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }
}

#[async_trait]
impl AudioSource for InstagramSource {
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
        self.load_media(&route.kind, &route.code)
            .await
            .unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved Instagram track"))?;
        let (kind, code) = info
            .identifier
            .split_once(':')
            .ok_or_else(|| String::from("invalid Instagram identifier"))?;
        let media = self
            .fetch_media(kind, code)
            .await?
            .ok_or_else(|| String::from("Instagram post unavailable or requires login"))?;
        let url = model::video_url(&media)
            .ok_or_else(|| String::from("Instagram post contains no video stream"))?;
        Ok(ctx.http_input_with_headers(
            &url,
            vec![
                (String::from("Referer"), String::from("https://www.instagram.com/")),
                (String::from("User-Agent"), String::from(USER_AGENT)),
            ],
        ))
    }
}
