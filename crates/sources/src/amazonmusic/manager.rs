use std::collections::HashMap;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use futures_util::future::join_all;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use serde::Deserialize;
use serde_json::{Value, json};
use songbird::input::Input;

use super::model::{self, SOURCE, USER_AGENT};
use super::region::Region;
use super::router::{self, RouteKind};
use crate::common::{encode_uri_component, load_error, now_ms};
use crate::config::SourcesConfig;
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const CONFIG_URL: &str = "https://music.amazon.com/config.json";
const MESK_HUB_ENDPOINT: &str = "https://eu.mesk.skill.music.a2z.com";
const FALLBACK_DEVICE_ID: &str = "13580682033287541";
const MAX_ALBUM_LOOKUPS: usize = 12;

#[derive(Default, Deserialize)]
struct WebConfig {
    #[serde(rename = "accessToken", default)]
    access_token: String,
    #[serde(default)]
    csrf: CsrfConfig,
    #[serde(rename = "deviceId", default)]
    device_id: String,
    #[serde(rename = "sessionId", default)]
    session_id: String,
    #[serde(default)]
    version: String,
}

#[derive(Default, Deserialize)]
struct CsrfConfig {
    #[serde(default)]
    token: String,
    #[serde(default)]
    ts: String,
    #[serde(default)]
    rnd: String,
}

#[derive(Clone, Copy)]
enum RouteEndpoint {
    MeskOnly,
    Regional,
    Search,
}

#[derive(Clone, Copy)]
struct SkillTarget<'a> {
    api_path: &'a str,
    segment: &'a str,
    id: &'a str,
    mode: RouteEndpoint,
}

pub struct AmazonMusicSource {
    client: crate::outbound::MediaClient,
    mirrors: Vec<String>,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<AmazonMusicSource> {
    let (common, _) = cfg.provider::<crate::config::NoOptions>(SOURCE)?;
    tracing::info!("amazonmusic source ready");
    Some(AmazonMusicSource { client: ctx.http().clone(), mirrors: common.mirrors })
}

impl AmazonMusicSource {
    async fn fetch_config(&self, region: Region) -> Result<WebConfig, String> {
        let info = region.info();
        let res = self
            .client
            .get(CONFIG_URL)
            .header("User-Agent", USER_AGENT)
            .header("Referer", format!("https://{}/", info.domain))
            .send()
            .await
            .map_err(|e| format!("Amazon Music config failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("Amazon Music config returned HTTP {}", res.status()));
        }
        res.json::<WebConfig>()
            .await
            .map_err(|e| format!("invalid Amazon Music config: {}", e.without_url()))
    }

    fn inner_headers(&self, cfg: &WebConfig, region: Region, segment: &str, id: &str) -> Value {
        let info = region.info();
        let dev_id =
            if cfg.device_id.trim().is_empty() { FALLBACK_DEVICE_ID } else { cfg.device_id.trim() };
        let auth = json!({
            "interface": "ClientAuthenticationInterface.v1_0.ClientTokenElement",
            "accessToken": cfg.access_token,
        })
        .to_string();
        let csrf = json!({
            "interface": "CSRFInterface.v1_0.CSRFHeaderElement",
            "token": cfg.csrf.token,
            "timestamp": cfg.csrf.ts,
            "rndNonce": cfg.csrf.rnd,
        })
        .to_string();

        json!({
            "x-amzn-authentication": auth,
            "x-amzn-device-model": "WEBPLAYER",
            "x-amzn-device-width": "1920",
            "x-amzn-device-family": "WebPlayer",
            "x-amzn-device-id": dev_id,
            "x-amzn-user-agent": USER_AGENT,
            "x-amzn-session-id": cfg.session_id,
            "x-amzn-device-height": "1080",
            "x-amzn-request-id": random_request_id(),
            "x-amzn-device-language": info.language,
            "x-amzn-currency-of-preference": info.currency,
            "x-amzn-os-version": "1.0",
            "x-amzn-application-version": cfg.version,
            "x-amzn-device-time-zone": "Asia/Calcutta",
            "x-amzn-timestamp": now_ms().to_string(),
            "x-amzn-csrf": csrf,
            "x-amzn-music-domain": info.domain,
            "x-amzn-referer": info.domain,
            "x-amzn-page-url": format!("https://{}/{segment}/{id}", info.domain),
            "x-amzn-feature-flags": info.feature_flags,
        })
    }

    async fn call_skill(
        &self,
        endpoint_base: &str,
        target: SkillTarget<'_>,
        cfg: &WebConfig,
        region: Region,
    ) -> Option<Value> {
        let info = region.info();
        let inner = self.inner_headers(cfg, region, target.segment, target.id);
        let url = match target.mode {
            RouteEndpoint::Search => format!(
                "{endpoint_base}/api/{}?keyword={}",
                target.api_path,
                encode_uri_component(target.id)
            ),
            _ => format!("{endpoint_base}/api/{}", target.api_path),
        };
        let accept_lang = format!("{},en;q=0.5", info.language.replace('_', "-"));

        let mut req = match target.mode {
            RouteEndpoint::Search => self.client.get(&url),
            RouteEndpoint::MeskOnly | RouteEndpoint::Regional => {
                let payload = json!({
                    "id": target.id,
                    "userHash": "{\"level\":\"LIBRARY_MEMBER\"}",
                    "headers": inner.to_string(),
                });
                self.client
                    .post(&url)
                    .header("content-type", "text/plain;charset=UTF-8")
                    .body(payload.to_string())
            }
        };
        if matches!(target.mode, RouteEndpoint::Search)
            && let Some(map) = inner.as_object()
        {
            for (k, v) in map {
                if let Some(s) = v.as_str() {
                    req = req.header(k, s);
                }
            }
        }
        let res = req
            .header("User-Agent", USER_AGENT)
            .header("accept", "*/*")
            .header("accept-language", accept_lang)
            .header("origin", format!("https://{}", info.domain))
            .header("referer", format!("https://{}/", info.domain))
            .header("sec-fetch-dest", "empty")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-site", "cross-site")
            .send()
            .await
            .ok()?;

        if !res.status().is_success() {
            return None;
        }
        let val: Value = res.json().await.ok()?;
        model::has_valid_template(&val).then_some(val)
    }

    async fn fetch_multi_region(
        &self,
        api_path: &str,
        segment: &str,
        id: &str,
        cfg: &WebConfig,
        hint: Option<Region>,
        mode: RouteEndpoint,
    ) -> Option<Value> {
        let target = SkillTarget { api_path, segment, id, mode };
        let base_for = |r: Region| match mode {
            RouteEndpoint::MeskOnly => MESK_HUB_ENDPOINT,
            RouteEndpoint::Regional | RouteEndpoint::Search => r.info().skill_endpoint,
        };
        let primary = hint.unwrap_or(Region::Us);
        if let Some(val) = self.call_skill(base_for(primary), target, cfg, primary).await {
            return Some(val);
        }
        let remaining: Vec<Region> =
            Region::FALLBACK_POOL.into_iter().filter(|&r| r != primary).collect();
        let results =
            join_all(remaining.iter().map(|&r| self.call_skill(base_for(r), target, cfg, r))).await;
        if let Some(hit) = results.into_iter().flatten().next() {
            return Some(hit);
        }
        if matches!(mode, RouteEndpoint::Regional) {
            return self.call_skill(MESK_HUB_ENDPOINT, target, cfg, primary).await;
        }
        None
    }

    async fn search(&self, query: &str) -> Result<LoadOutcome, String> {
        let cfg = self.fetch_config(Region::Us).await?;
        let Some(data) = self
            .fetch_multi_region(
                "searchCatalogTracks",
                "search",
                query,
                &cfg,
                None,
                RouteEndpoint::Search,
            )
            .await
        else {
            return Ok(LoadOutcome::Empty);
        };
        let basic = model::parse_search_tracks(&data);
        if basic.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let enriched = join_all(basic.into_iter().take(10).map(|fallback| async {
            let tid = fallback.info().map(|i| i.identifier.clone()).unwrap_or_default();
            if let Some(raw) = self
                .fetch_multi_region(
                    "cosmicTrack/displayCatalogTrack",
                    "tracks",
                    &tid,
                    &cfg,
                    Some(Region::Us),
                    RouteEndpoint::MeskOnly,
                )
                .await
                && let Some(full) = model::parse_track(&tid, &raw)
            {
                return full;
            }
            fallback
        }))
        .await;
        Ok(LoadOutcome::Search(enriched))
    }

    async fn track(&self, id: &str, hint: Option<Region>) -> Result<LoadOutcome, String> {
        let cfg = self.fetch_config(hint.unwrap_or(Region::Us)).await?;
        let Some(data) = self
            .fetch_multi_region(
                "cosmicTrack/displayCatalogTrack",
                "tracks",
                id,
                &cfg,
                hint,
                RouteEndpoint::MeskOnly,
            )
            .await
        else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::parse_track(id, &data).map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn collection(
        &self,
        id: &str,
        api_path: &str,
        segment: &str,
        meta_kind: &str,
        hint: Option<Region>,
        mode: RouteEndpoint,
    ) -> Result<LoadOutcome, String> {
        let cfg = self.fetch_config(hint.unwrap_or(Region::Us)).await?;
        let Some(data) = self.fetch_multi_region(api_path, segment, id, &cfg, hint, mode).await
        else {
            return Ok(LoadOutcome::Empty);
        };
        let mut extra_durations = HashMap::new();
        if meta_kind == "artist" {
            let album_ids = model::artist_album_ids(&data, MAX_ALBUM_LOOKUPS);
            let pages = join_all(album_ids.iter().map(|aid| {
                self.fetch_multi_region(
                    "showCatalogAlbum",
                    "albums",
                    aid,
                    &cfg,
                    hint,
                    RouteEndpoint::Regional,
                )
            }))
            .await;
            for page in pages.into_iter().flatten() {
                extra_durations.extend(model::extract_durations_from_widgets(&page));
            }
        }
        Ok(model::parse_collection(id, segment, meta_kind, &data, &extra_durations)
            .map_or(LoadOutcome::Empty, LoadOutcome::Playlist))
    }

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier) else {
            return LoadOutcome::Empty;
        };
        let res = match route {
            RouteKind::Search(q) => self.search(&q).await,
            RouteKind::Track { id, region } => self.track(&id, region).await,
            RouteKind::Album { id, region } => {
                self.collection(
                    &id,
                    "showCatalogAlbum",
                    "albums",
                    "album",
                    region,
                    RouteEndpoint::Regional,
                )
                .await
            }
            RouteKind::Playlist { id, region } => {
                self.collection(
                    &id,
                    "showCatalogPlaylist",
                    "playlists",
                    "playlist",
                    region,
                    RouteEndpoint::MeskOnly,
                )
                .await
            }
            RouteKind::Artist { id, region } => {
                self.collection(
                    &id,
                    "explore/v1/showCatalogArtist",
                    "artists",
                    "artist",
                    region,
                    RouteEndpoint::MeskOnly,
                )
                .await
            }
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

fn random_request_id() -> String {
    let mut x = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0x9e37_79b9_7f4a_7c15_u64, |d| u64::try_from(d.as_nanos()).unwrap_or(1));
    if x == 0 {
        x = 0x517c_c1b7_2722_0a95;
    }
    let mut out = String::with_capacity(13);
    for _ in 0..13 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let idx = (x % 36) as u8;
        let ch = if idx < 10 { b'0' + idx } else { b'a' + (idx - 10) };
        out.push(char::from(ch));
    }
    out
}

#[async_trait]
impl AudioSource for AmazonMusicSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn mirror_providers(&self) -> Option<&[String]> {
        Some(&self.mirrors)
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(identifier)
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        self.resolve(identifier).await
    }

    async fn open(&self, _track: &Track, _ctx: &SourceContext) -> Result<Input, String> {
        Err(String::from("amazonmusic tracks require mirror playback via SourceRegistry"))
    }
}
