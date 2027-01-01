use std::sync::Mutex;

use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use serde_json::{Value, json};
use songbird::input::Input;

use super::model::{self, GQL_URL, METADATA_HASH, SOURCE, TWITCH_URL, USER_AGENT, USHER_BASE};
use super::router;
use crate::common::{build_live_track, encode_uri_component, load_error};
use crate::config::{NoOptions, SourcesConfig};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const ACCESS_TOKEN_QUERY: &str = "query PlaybackAccessToken_Template($login: String!, $isLive: Boolean!, $vodID: ID!, $isVod: Boolean!, $playerType: String!) { streamPlaybackAccessToken(channelName: $login, params: { platform: \"web\", playerBackend: \"mediaplayer\", playerType: $playerType }) @include(if: $isLive) { value signature __typename } videoPlaybackAccessToken(id: $vodID, params: { platform: \"web\", playerBackend: \"mediaplayer\", playerType: $playerType }) @include(if: $isVod) { value signature __typename } }";

#[derive(Clone)]
struct TwitchHeaders {
    client_id: String,
    device_id: String,
}

pub struct TwitchSource {
    client: crate::outbound::MediaClient,
    headers: Mutex<Option<TwitchHeaders>>,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<TwitchSource> {
    let _ = cfg.provider::<NoOptions>(SOURCE)?;
    tracing::info!("twitch source ready");
    Some(TwitchSource { client: ctx.http().clone(), headers: Mutex::new(None) })
}

impl TwitchSource {
    async fn headers(&self, force: bool) -> Result<TwitchHeaders, String> {
        if !force {
            let guard = self.headers.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(h) = guard.as_ref() {
                return Ok(h.clone());
            }
        }
        let res = self
            .client
            .get(TWITCH_URL)
            .header("User-Agent", USER_AGENT)
            .header("Accept", "text/html")
            .send()
            .await
            .map_err(|e| format!("Twitch bootstrap page failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("Twitch returned HTTP {}", res.status()));
        }
        let mut device_id = String::new();
        for hdr in res.headers().get_all(reqwest::header::SET_COOKIE) {
            let Ok(text) = hdr.to_str() else { continue };
            if let Some(uid) = model::extract_between(text, "unique_id=", ";")
                && !uid.trim().is_empty()
            {
                device_id = uid.trim().to_owned();
                break;
            }
        }
        let html = res
            .text()
            .await
            .map_err(|e| format!("Twitch HTML read failed: {}", e.without_url()))?;
        let client_id = model::extract_between(&html, "clientId=\"", "\"")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("Twitch clientId missing from root page"))?
            .to_owned();
        if device_id.is_empty() {
            device_id = String::from("kairo-twitch-device");
        }
        let creds = TwitchHeaders { client_id, device_id };
        *self.headers.lock().unwrap_or_else(|e| e.into_inner()) = Some(creds.clone());
        Ok(creds)
    }

    async fn gql_post(&self, payload: Value) -> Result<(Value, TwitchHeaders), String> {
        for attempt in 0..2 {
            let hdrs = self.headers(attempt > 0).await?;
            let res = self
                .client
                .post(GQL_URL)
                .header("User-Agent", USER_AGENT)
                .header("Client-ID", &hdrs.client_id)
                .header("X-Device-ID", &hdrs.device_id)
                .json(&payload)
                .send()
                .await
                .map_err(|e| format!("Twitch GraphQL failed: {e}"))?;
            if matches!(res.status().as_u16(), 401 | 403) && attempt == 0 {
                continue;
            }
            if !res.status().is_success() {
                return Err(format!("Twitch GraphQL returned HTTP {}", res.status()));
            }
            let json = res
                .json::<Value>()
                .await
                .map_err(|e| format!("invalid Twitch GraphQL JSON: {}", e.without_url()))?;
            return Ok((json, hdrs));
        }
        Err(String::from("Twitch GraphQL authentication failed"))
    }

    async fn load_channel(&self, channel: &str) -> Result<LoadOutcome, String> {
        let payload = json!({
            "operationName": "StreamMetadata",
            "variables": { "channelLogin": channel },
            "extensions": {
                "persistedQuery": {
                    "version": 1,
                    "sha256Hash": METADATA_HASH,
                }
            }
        });
        let (data, _) = self.gql_post(payload).await?;
        let Some(user) = data.pointer("/data/user").filter(|v| !v.is_null()) else {
            return Ok(LoadOutcome::Empty);
        };
        if user.pointer("/stream/type").is_none_or(Value::is_null) {
            return Ok(LoadOutcome::Empty);
        }
        let title = user
            .pointer("/lastBroadcast/title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(|| format!("{channel} Live"), str::to_owned);
        let url = format!("https://www.twitch.tv/{channel}");

        Ok(LoadOutcome::Track(build_live_track(
            channel.to_owned(),
            title,
            channel.to_owned(),
            Some(url),
            SOURCE,
            Some(model::preview_thumbnail(channel)),
        )))
    }

    async fn open_channel(&self, channel: &str) -> Result<(String, TwitchHeaders), String> {
        let payload = json!({
            "operationName": "PlaybackAccessToken_Template",
            "query": ACCESS_TOKEN_QUERY,
            "variables": {
                "isLive": true,
                "login": channel,
                "isVod": false,
                "vodID": "",
                "playerType": "site",
            }
        });
        let (tok_json, hdrs) = self.gql_post(payload).await?;
        let tok_node = tok_json
            .pointer("/data/streamPlaybackAccessToken")
            .filter(|v| !v.is_null())
            .ok_or_else(|| format!("Twitch channel '{channel}' is offline or unavailable"))?;
        let value = tok_node
            .get("value")
            .and_then(Value::as_str)
            .ok_or_else(|| String::from("Twitch playback token missing value"))?;
        let sig = tok_node
            .get("signature")
            .and_then(Value::as_str)
            .ok_or_else(|| String::from("Twitch playback token missing signature"))?;

        let usher_url = format!(
            "{USHER_BASE}/{channel}.m3u8?token={}&sig={}&allow_source=true&allow_spectre=true&allow_audio_only=true&player_backend=html5&expgroup=regular",
            encode_uri_component(value),
            encode_uri_component(sig),
        );
        let res = self
            .client
            .get(&usher_url)
            .header("User-Agent", USER_AGENT)
            .header("Client-ID", &hdrs.client_id)
            .header("X-Device-ID", &hdrs.device_id)
            .send()
            .await
            .map_err(|e| format!("Twitch usher request failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("Twitch usher returned HTTP {}", res.status()));
        }
        let m3u8 = res
            .text()
            .await
            .map_err(|e| format!("Twitch playlist read failed: {}", e.without_url()))?;
        let stream_url = model::pick_stream_playlist_url(&m3u8)
            .ok_or_else(|| String::from("Twitch returned no playable HLS stream"))?;
        Ok((stream_url, hdrs))
    }
}

#[async_trait]
impl AudioSource for TwitchSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(identifier)
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        let Some(channel) = router::channel_from_url(identifier) else {
            return LoadOutcome::Empty;
        };
        self.load_channel(&channel)
            .await
            .unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved Twitch track"))?;
        let channel = router::channel_from_url(&info.identifier)
            .unwrap_or_else(|| info.identifier.trim().to_ascii_lowercase());
        let (stream_url, hdrs) = self.open_channel(&channel).await?;
        Ok(ctx.hls_input_with_headers(
            &stream_url,
            vec![
                (String::from("Client-ID"), hdrs.client_id),
                (String::from("X-Device-ID"), hdrs.device_id),
            ],
        ))
    }
}
