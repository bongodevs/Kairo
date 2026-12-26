use std::io::{self, Read, Seek, SeekFrom};
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use reqwest::header::{LOCATION, SET_COOKIE};
use serde_json::{Value, json};
use songbird::input::core::io::MediaSource;
use songbird::input::{AudioStream, AudioStreamError, Compose, HttpRequest, Input};
use tokio::sync::watch;

use super::model::{self, DEFAULT_ACTION_TRACK_ID, NicoOptions, SOURCE, USER_AGENT, watch_url};
use super::router;
use crate::common::{encode_uri_component, load_error, no_redirect_client};
use crate::config::SourcesConfig;
use crate::source::{AudioSource, LoadOutcome, SourceContext};

pub struct NicoSource {
    client: reqwest::Client,
    no_redirect: reqwest::Client,
    opts: NicoOptions,
    cookie: tokio::sync::Mutex<Option<String>>,
    action_track_id: Mutex<String>,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<NicoSource> {
    let (_common, opts) = cfg.provider::<NicoOptions>(SOURCE)?;
    tracing::info!("nico source ready");
    Some(NicoSource {
        client: ctx.http().clone(),
        no_redirect: no_redirect_client(ctx.timeout(), ctx.http()),
        opts,
        cookie: tokio::sync::Mutex::new(None),
        action_track_id: Mutex::new(String::from(DEFAULT_ACTION_TRACK_ID)),
    })
}

impl NicoSource {
    fn current_track_id(&self) -> String {
        self.action_track_id.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn update_track_id(&self, data: &Value) {
        if let Some(id) =
            data.pointer("/client/watchTrackId").and_then(Value::as_str).filter(|s| !s.is_empty())
        {
            *self.action_track_id.lock().unwrap_or_else(|e| e.into_inner()) = id.to_owned();
        }
    }

    async fn session_cookie(&self) -> Result<Option<String>, String> {
        let mut guard = self.cookie.lock().await;
        if let Some(cached) = guard.as_ref() {
            return Ok(Some(cached.clone()));
        }
        let Some(email) = self.opts.email.as_deref().filter(|s| !s.trim().is_empty()) else {
            return Ok(None);
        };
        let Some(password) = self.opts.password.as_deref().filter(|s| !s.is_empty()) else {
            return Ok(None);
        };

        let form_body = format!(
            "mail_tel={}&password={}",
            encode_uri_component(email),
            encode_uri_component(password)
        );
        let res = self
            .no_redirect
            .post("https://account.nicovideo.jp/login/redirector?show_button_twitter=1&site=niconico&show_button_facebook=1")
            .header("User-Agent", USER_AGENT)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(form_body)
            .send()
            .await
            .map_err(|e| format!("NicoNico login request failed: {e}"))?;

        if res.status().as_u16() != 302 {
            return Err(format!("NicoNico login failed with HTTP {}", res.status()));
        }
        if let Some(loc) = res.headers().get(LOCATION).and_then(|v| v.to_str().ok())
            && loc.contains("message=")
        {
            return Err(String::from("NicoNico login credentials rejected"));
        }
        let cookies = collect_cookies(res.headers().get_all(SET_COOKIE));
        if cookies.is_empty() {
            return Err(String::from("NicoNico login did not return a session cookie"));
        }
        *guard = Some(cookies.clone());
        Ok(Some(cookies))
    }

    async fn fetch_thumb(&self, id: &str) -> Result<Option<String>, String> {
        let res = self
            .client
            .get(format!("https://ext.nicovideo.jp/api/getthumbinfo/{id}"))
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| format!("NicoNico metadata request failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(format!("NicoNico metadata returned HTTP {}", res.status()));
        }
        res.text().await.map(Some).map_err(|e| format!("NicoNico XML read failed: {e}"))
    }

    async fn fetch_watch_data(&self, id: &str) -> Result<Option<Value>, String> {
        let cookie = self.session_cookie().await?;
        let track_id = self.current_track_id();
        let api_url = format!(
            "https://www.nicovideo.jp/api/watch/v3_guest/{id}?_frontendId=6&_frontendVersion=0&actionTrackId={track_id}&i18nLanguage=en-us"
        );
        let mut req = self.client.get(&api_url).header("User-Agent", USER_AGENT);
        if let Some(ref c) = cookie {
            req = req.header("Cookie", c);
        }
        if let Ok(res) = req.send().await
            && res.status().is_success()
            && let Ok(body) = res.json::<Value>().await
            && let Some(data) = body.get("data").filter(|v| !v.is_null())
        {
            self.update_track_id(data);
            return Ok(Some(data.clone()));
        }

        let mut page_req = self.client.get(watch_url(id)).header("User-Agent", USER_AGENT);
        if let Some(ref c) = cookie {
            page_req = page_req.header("Cookie", c);
        }
        let res = page_req.send().await.map_err(|e| format!("NicoNico watch page failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(format!("NicoNico watch page returned HTTP {}", res.status()));
        }
        let html = res.text().await.map_err(|e| format!("NicoNico watch HTML failed: {e}"))?;
        let data = model::extract_watch_data(&html);
        if let Some(ref d) = data {
            self.update_track_id(d);
        }
        Ok(data)
    }

    async fn open_domand(
        &self,
        id: &str,
        data: &Value,
        ctx: &SourceContext,
    ) -> Result<Option<Input>, String> {
        let Some(selection) = model::select_domand(data) else {
            return Ok(None);
        };
        let track_id = self.current_track_id();
        let url = format!(
            "https://nvapi.nicovideo.jp/v1/watch/{id}/access-rights/hls?actionTrackId={track_id}"
        );
        let mut req = self
            .client
            .post(&url)
            .header("User-Agent", USER_AGENT)
            .header("Origin", "https://www.nicovideo.jp")
            .header("Referer", "https://www.nicovideo.jp/")
            .header("X-Access-Right-Key", &selection.access_right_key)
            .header("X-Frontend-Id", "6")
            .header("X-Frontend-Version", "0")
            .header("X-Request-With", "https://www.nicovideo.jp")
            .json(&json!({ "outputs": selection.outputs }));

        let session_cookie = self.session_cookie().await?;
        if let Some(ref c) = session_cookie {
            req = req.header("Cookie", c);
        }
        let res =
            req.send().await.map_err(|e| format!("NicoNico HLS rights request failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("NicoNico HLS rights returned HTTP {}", res.status()));
        }

        let mut cookie_parts = Vec::new();
        if let Some(c) = session_cookie {
            cookie_parts.push(c);
        }
        let domand_cookies = collect_cookies(res.headers().get_all(SET_COOKIE));
        if !domand_cookies.is_empty() {
            cookie_parts.push(domand_cookies);
        }
        let merged_cookie = cookie_parts.join("; ");

        let body: Value =
            res.json().await.map_err(|e| format!("invalid NicoNico HLS rights JSON: {e}"))?;
        let master_url = body
            .pointer("/data/contentUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("NicoNico HLS response missing contentUrl"))?
            .to_owned();

        let mut headers = vec![
            (String::from("User-Agent"), String::from(USER_AGENT)),
            (String::from("Referer"), String::from("https://www.nicovideo.jp/")),
            (String::from("Origin"), String::from("https://www.nicovideo.jp")),
        ];
        if !merged_cookie.is_empty() {
            headers.push((String::from("Cookie"), merged_cookie));
        }

        let mut playlist_req = self.client.get(&master_url);
        for (k, v) in &headers {
            playlist_req = playlist_req.header(k.as_str(), v.as_str());
        }
        let target_url = match playlist_req.send().await {
            Ok(m3u8_res) if m3u8_res.status().is_success() => {
                let text = m3u8_res.text().await.unwrap_or_default();
                model::extract_hls_audio_url(&text, &master_url).unwrap_or(master_url)
            }
            _ => master_url,
        };

        Ok(Some(ctx.vod_hls_input_with_headers(&target_url, headers)))
    }

    async fn open_dmc(&self, data: &Value, ctx: &SourceContext) -> Result<Option<Input>, String> {
        let Some(session_obj) = data.pointer("/media/delivery/movie/session") else {
            return Ok(None);
        };
        let payload = model::build_dmc_session_payload(session_obj)
            .ok_or_else(|| String::from("NicoNico DMC session payload incomplete"))?;

        let res = self
            .client
            .post("https://api.dmc.nico/api/sessions?_format=json")
            .header("User-Agent", USER_AGENT)
            .header("Origin", "https://www.nicovideo.jp")
            .header("Referer", "https://www.nicovideo.jp/")
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("NicoNico DMC session failed: {e}"))?;
        if res.status().as_u16() != 201 && !res.status().is_success() {
            return Err(format!("NicoNico DMC session returned HTTP {}", res.status()));
        }
        let info: Value =
            res.json().await.map_err(|e| format!("invalid NicoNico DMC JSON: {e}"))?;
        let data_node =
            info.get("data").ok_or_else(|| String::from("NicoNico DMC response missing data"))?;
        let session = data_node
            .get("session")
            .ok_or_else(|| String::from("NicoNico DMC response missing session"))?;
        let session_id = session
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("NicoNico DMC response missing session id"))?;
        let content_uri = session
            .get("content_uri")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("NicoNico DMC response missing content_uri"))?
            .to_owned();

        let lifetime_ms = session
            .pointer("/keep_method/heartbeat/lifetime")
            .and_then(Value::as_u64)
            .unwrap_or(120_000);
        let interval_ms = lifetime_ms.saturating_sub(5_000).max(5_000);
        let heartbeat_url =
            format!("https://api.dmc.nico/api/sessions/{session_id}?_format=json&_method=PUT");

        let inner = HttpRequest::with_client_headers(
            ctx.sb_http(),
            content_uri,
            std::iter::empty::<(&str, &str)>(),
        );
        Ok(Some(
            HeartbeatingInput {
                inner,
                client: self.client.clone(),
                heartbeat_url,
                interval: Duration::from_millis(interval_ms),
                initial_payload: data_node.clone(),
            }
            .into(),
        ))
    }
}

#[async_trait]
impl AudioSource for NicoSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(identifier)
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        let Some(id) = router::video_id(identifier) else {
            return LoadOutcome::Empty;
        };
        if let Ok(Some(xml)) = self.fetch_thumb(&id).await
            && let Some(track) = model::parse_thumb_xml(&id, &xml)
        {
            return LoadOutcome::Track(track);
        }
        self.fetch_watch_data(&id)
            .await
            .map(|opt| opt.and_then(|d| model::parse_watch_track(&id, &d)))
            .map(|track| track.map_or(LoadOutcome::Empty, LoadOutcome::Track))
            .unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved NicoNico track"))?;
        let data = self
            .fetch_watch_data(&info.identifier)
            .await?
            .ok_or_else(|| String::from("NicoNico video unavailable"))?;

        if let Some(input) = self.open_domand(&info.identifier, &data, ctx).await? {
            return Ok(input);
        }
        if let Some(input) = self.open_dmc(&data, ctx).await? {
            return Ok(input);
        }
        Err(String::from("NicoNico video has no supported playback stream"))
    }
}

fn collect_cookies<'a>(
    headers: impl IntoIterator<Item = &'a reqwest::header::HeaderValue>,
) -> String {
    headers
        .into_iter()
        .filter_map(|v| v.to_str().ok())
        .filter_map(|raw| raw.split(';').next())
        .map(str::trim)
        .filter(|pair| !pair.is_empty())
        .collect::<Vec<_>>()
        .join("; ")
}

struct HeartbeatingInput {
    inner: HttpRequest,
    client: reqwest::Client,
    heartbeat_url: String,
    interval: Duration,
    initial_payload: Value,
}

impl From<HeartbeatingInput> for Input {
    fn from(val: HeartbeatingInput) -> Self {
        Self::Lazy(Box::new(val))
    }
}

#[async_trait]
impl Compose for HeartbeatingInput {
    fn create(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        Err(AudioStreamError::Unsupported)
    }

    async fn create_async(
        &mut self,
    ) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        let stream = self.inner.create_async().await?;
        let (stop_tx, mut stop_rx) = watch::channel(false);

        let client = self.client.clone();
        let url = self.heartbeat_url.clone();
        let interval = self.interval;
        let mut payload = self.initial_payload.clone();

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    changed = stop_rx.changed() => {
                        if changed.is_err() || *stop_rx.borrow() {
                            break;
                        }
                    }
                    () = tokio::time::sleep(interval) => {
                        match client
                            .post(&url)
                            .header("User-Agent", USER_AGENT)
                            .header("Origin", "https://www.nicovideo.jp")
                            .header("Referer", "https://www.nicovideo.jp/")
                            .json(&payload)
                            .send()
                            .await
                        {
                            Ok(res) if res.status().is_success() => {
                                if let Ok(body) = res.json::<Value>().await
                                    && let Some(next_data) = body.get("data")
                                {
                                    payload = next_data.clone();
                                }
                            }
                            Ok(res) => {
                                tracing::warn!(status = %res.status(), "NicoNico DMC heartbeat failed");
                                break;
                            }
                            Err(err) => {
                                tracing::warn!(%err, "NicoNico DMC heartbeat error");
                                break;
                            }
                        }
                    }
                }
            }
        });

        Ok(AudioStream {
            input: Box::new(HeartbeatingMediaSource { inner: stream.input, stop_tx }),
        })
    }

    fn should_create_async(&self) -> bool {
        true
    }
}

struct HeartbeatingMediaSource {
    inner: Box<dyn MediaSource>,
    stop_tx: watch::Sender<bool>,
}

impl Drop for HeartbeatingMediaSource {
    fn drop(&mut self) {
        let _ = self.stop_tx.send(true);
    }
}

impl Read for HeartbeatingMediaSource {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Seek for HeartbeatingMediaSource {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.inner.seek(pos)
    }
}

impl MediaSource for HeartbeatingMediaSource {
    fn is_seekable(&self) -> bool {
        self.inner.is_seekable()
    }

    fn byte_len(&self) -> Option<u64> {
        self.inner.byte_len()
    }
}
