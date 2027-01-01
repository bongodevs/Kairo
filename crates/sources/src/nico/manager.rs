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
use crate::common::{encode_uri_component, load_error};
use crate::config::SourcesConfig;
use crate::hls::{Cookie, VodHlsInput};
use crate::source::{AudioSource, LoadOutcome, SourceContext};

pub struct NicoSource {
    client: crate::outbound::MediaClient,
    no_redirect: crate::outbound::MediaClient,
    opts: NicoOptions,
    cookie: tokio::sync::Mutex<Option<Vec<Cookie>>>,
    action_track_id: Mutex<String>,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<NicoSource> {
    let (_common, opts) = cfg.provider::<NicoOptions>(SOURCE)?;
    tracing::info!("nico source ready");
    Some(NicoSource {
        client: ctx.http().clone(),
        no_redirect: ctx.no_redirect.clone(),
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

    async fn session_cookie(&self) -> Result<Option<Vec<Cookie>>, String> {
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
        let cookies = collect_cookies(res.url(), res.headers().get_all(SET_COOKIE));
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
        res.text()
            .await
            .map(Some)
            .map_err(|e| format!("NicoNico XML read failed: {}", e.without_url()))
    }

    async fn fetch_watch_data(&self, id: &str) -> Result<Option<Value>, String> {
        let cookie = self.session_cookie().await?;
        let track_id = self.current_track_id();
        let api_url = format!(
            "https://www.nicovideo.jp/api/watch/v3_guest/{id}?_frontendId=6&_frontendVersion=0&actionTrackId={track_id}&i18nLanguage=en-us"
        );
        let mut req = self.no_redirect.get(&api_url).header("User-Agent", USER_AGENT);
        if let Some(c) = cookie_header(cookie.as_deref(), &api_url) {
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

        let mut page_req = self.no_redirect.get(watch_url(id)).header("User-Agent", USER_AGENT);
        if let Some(c) = cookie_header(cookie.as_deref(), &watch_url(id)) {
            page_req = page_req.header("Cookie", c);
        }
        let res = page_req.send().await.map_err(|e| format!("NicoNico watch page failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(format!("NicoNico watch page returned HTTP {}", res.status()));
        }
        let html = res
            .text()
            .await
            .map_err(|e| format!("NicoNico watch HTML failed: {}", e.without_url()))?;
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
            .no_redirect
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
        if let Some(c) = cookie_header(session_cookie.as_deref(), &url) {
            req = req.header("Cookie", c);
        }
        let res =
            req.send().await.map_err(|e| format!("NicoNico HLS rights request failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("NicoNico HLS rights returned HTTP {}", res.status()));
        }

        let mut cookies = session_cookie.unwrap_or_default();
        cookies.extend(collect_cookies(res.url(), res.headers().get_all(SET_COOKIE)));

        let body: Value = res
            .json()
            .await
            .map_err(|e| format!("invalid NicoNico HLS rights JSON: {}", e.without_url()))?;
        let master_url = body
            .pointer("/data/contentUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("NicoNico HLS response missing contentUrl"))?
            .to_owned();

        let headers = vec![
            (String::from("User-Agent"), String::from(USER_AGENT)),
            (String::from("Referer"), String::from("https://www.nicovideo.jp/")),
            (String::from("Origin"), String::from("https://www.nicovideo.jp")),
        ];
        Ok(Some(
            VodHlsInput::new(ctx.no_redirect.for_hls(), master_url, headers)
                .with_cookies(cookies)
                .into(),
        ))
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
        let info: Value = res
            .json()
            .await
            .map_err(|e| format!("invalid NicoNico DMC JSON: {}", e.without_url()))?;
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

fn cookie_header(cookies: Option<&[Cookie]>, target: &str) -> Option<String> {
    Cookie::header(cookies?, &reqwest::Url::parse(target).ok()?)
}

fn collect_cookies<'a>(
    source: &reqwest::Url,
    headers: impl IntoIterator<Item = &'a reqwest::header::HeaderValue>,
) -> Vec<Cookie> {
    headers.into_iter().filter_map(|v| Cookie::parse(source, v.to_str().ok()?)).collect()
}

struct HeartbeatingInput {
    inner: HttpRequest,
    client: crate::outbound::MediaClient,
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

#[cfg(test)]
#[test]
fn redaction_respects_nico_cookie_scope() {
    use reqwest::header::HeaderValue;
    let headers = [
        HeaderValue::from_static("local=fake; Path=/login; Secure"),
        HeaderValue::from_static("shared=fake; Domain=.nicovideo.jp; Path=/api; Secure"),
    ];
    let origin = reqwest::Url::parse("https://account.nicovideo.jp/login/redirector").unwrap();
    let cookies = collect_cookies(&origin, &headers);
    assert_eq!(
        cookie_header(Some(&cookies), "https://www.nicovideo.jp/api/watch").as_deref(),
        Some("shared=fake")
    );
    for target in [
        "https://www.nicovideo.jp/apix",
        "https://other.example/api",
        "http://www.nicovideo.jp/api",
    ] {
        assert!(cookie_header(Some(&cookies), target).is_none());
    }

    // Subdomain cookie (e.g. Domain=.domand.nicovideo.jp) and bare nicovideo.jp source.
    let sub_origin =
        reqwest::Url::parse("https://delivery.domand.nicovideo.jp/hls/master").unwrap();
    let sub_cookies = collect_cookies(
        &sub_origin,
        &[
            HeaderValue::from_static("domand=ok; Domain=.domand.nicovideo.jp; Path=/hls; Secure"),
            HeaderValue::from_static("bad1=x; Domain=.other.example; Path=/; Secure"),
            HeaderValue::from_static("bad2=x; Domain=.jp; Path=/; Secure"),
            HeaderValue::from_static("bad3=x; Domain=.evil.domand.nicovideo.jp; Path=/; Secure"),
            HeaderValue::from_static("bad4=x; Domain=.other.nicovideo.jp; Path=/; Secure"),
        ],
    );
    assert_eq!(
        cookie_header(Some(&sub_cookies), "https://delivery.domand.nicovideo.jp/hls/seg")
            .as_deref(),
        Some("domand=ok")
    );
    assert_eq!(
        cookie_header(Some(&sub_cookies), "https://a.domand.nicovideo.jp/hls/seg").as_deref(),
        Some("domand=ok")
    );
    for target in [
        "https://www.nicovideo.jp/hls/seg",
        "https://evilnicovideo.jp/hls/seg",
        "https://domand.nicovideo.jp.evil.example/hls/seg",
    ] {
        assert!(cookie_header(Some(&sub_cookies), target).is_none(), "leaked to {target}");
    }

    // Bare nicovideo.jp source setting Domain=.nicovideo.jp.
    let bare_origin = reqwest::Url::parse("https://nicovideo.jp/login").unwrap();
    let bare_cookies = collect_cookies(
        &bare_origin,
        &[HeaderValue::from_static("apex=ok; Domain=.nicovideo.jp; Path=/; Secure")],
    );
    assert_eq!(
        cookie_header(Some(&bare_cookies), "https://WWW.NICOVIDEO.JP/watch/sm1").as_deref(),
        Some("apex=ok")
    );
    assert!(cookie_header(Some(&bare_cookies), "https://notnicovideo.jp/watch/sm1").is_none());
}
