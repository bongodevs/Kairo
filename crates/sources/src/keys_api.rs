use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::Mutex;

use crate::config::SourcesConfig;

const REASON_LIMIT: usize = 200;

#[derive(Debug, Clone, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct KeysApiConfig {
    pub enabled: bool,
    pub url: String,
    pub token: String,
    pub timeout_seconds: u64,
    pub rotation_threshold: u32,
    pub providers: BTreeMap<String, String>,
}

impl Default for KeysApiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            url: String::new(),
            token: String::new(),
            timeout_seconds: 10,
            rotation_threshold: 1,
            providers: BTreeMap::new(),
        }
    }
}

#[derive(Clone)]
pub(crate) struct KeyLease {
    pub id: String,
    pub slug: String,
    pub secret: String,
}

#[derive(Serialize)]
struct StatusReport<'a> {
    status: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
}

struct SlotState {
    lease: Option<KeyLease>,
    uses: u32,
}

#[derive(Clone)]
pub(crate) struct KeysApiClient {
    http: crate::outbound::MediaClient,
    base_url: String,
    token: String,
    timeout: Duration,
    rotate_after: u32,
    providers: BTreeMap<String, String>,
    slots: Arc<Mutex<BTreeMap<String, SlotState>>>,
    generation: Arc<AtomicU32>,
}

impl KeysApiClient {
    pub(crate) fn from_sources_config(
        cfg: &SourcesConfig,
        http: crate::outbound::MediaClient,
    ) -> Option<Self> {
        let mut parsed = cfg
            .extra
            .get("keysApi")
            .and_then(|v| serde_json::from_value::<KeysApiConfig>(v.clone()).ok())
            .unwrap_or_default();

        if parsed.url.trim().is_empty()
            && let Ok(env_url) = std::env::var("KAIRO_KEYS_API_URL")
        {
            parsed.url = env_url;
        }
        if parsed.token.trim().is_empty()
            && let Ok(env_tok) = std::env::var("KAIRO_KEYS_API_TOKEN")
        {
            parsed.token = env_tok;
        }

        let base_url = parsed.url.trim().trim_end_matches('/').to_owned();
        let token = parsed.token.trim().to_owned();
        if !parsed.enabled || base_url.is_empty() || token.is_empty() {
            return None;
        }
        let timeout = Duration::from_secs(parsed.timeout_seconds.max(1));
        Some(Self {
            http,
            base_url,
            token,
            timeout,
            rotate_after: parsed.rotation_threshold.max(1),
            providers: parsed.providers,
            slots: Arc::new(Mutex::new(BTreeMap::new())),
            generation: Arc::new(AtomicU32::new(0)),
        })
    }

    pub(crate) fn slug_for<'a>(&'a self, default_slug: &'a str) -> &'a str {
        self.providers
            .get(default_slug)
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(default_slug)
    }

    pub(crate) async fn acquire(
        &self,
        default_slug: &str,
        secret_field: &str,
        force_new: bool,
    ) -> Result<KeyLease, String> {
        let slug = self.slug_for(default_slug).to_owned();
        {
            let guard = self.slots.lock().await;
            if !force_new
                && let Some(slot) = guard.get(&slug)
                && let Some(lease) = &slot.lease
            {
                return Ok(lease.clone());
            }
        }

        let fresh = self.fetch_remote(&slug, secret_field).await?;
        let mut guard = self.slots.lock().await;
        guard.insert(slug, SlotState { lease: Some(fresh.clone()), uses: 0 });
        self.generation.fetch_add(1, Ordering::Relaxed);
        Ok(fresh)
    }

    pub(crate) async fn record_success(&self, lease: &KeyLease) {
        let should_release = {
            let mut guard = self.slots.lock().await;
            let Some(slot) = guard.get_mut(&lease.slug) else {
                return;
            };
            if slot.lease.as_ref().is_none_or(|cur| cur.id != lease.id) {
                return;
            }
            slot.uses = slot.uses.saturating_add(1);
            if slot.uses >= self.rotate_after {
                slot.lease = None;
                slot.uses = 0;
                true
            } else {
                false
            }
        };
        if should_release {
            self.spawn_report(&lease.slug, &lease.id, "working", None);
        }
    }

    pub(crate) async fn report_failure(&self, lease: &KeyLease, status: &str, reason: &str) {
        {
            let mut guard = self.slots.lock().await;
            if let Some(slot) = guard.get_mut(&lease.slug)
                && slot.lease.as_ref().is_some_and(|cur| cur.id == lease.id)
            {
                slot.lease = None;
                slot.uses = 0;
            }
        }
        self.spawn_report(&lease.slug, &lease.id, status, Some(reason));
    }

    async fn fetch_remote(&self, slug: &str, secret_field: &str) -> Result<KeyLease, String> {
        let url = format!("{}/api/{slug}", self.base_url);
        let res = self
            .http
            .get(&url)
            .bearer_auth(&self.token)
            .header("Accept", "application/json")
            .timeout(self.timeout)
            .send()
            .await
            .map_err(|e| format!("keys-api fetch for '{slug}' failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("keys-api returned HTTP {} for '{slug}'", res.status()));
        }
        let body: Value = res
            .json()
            .await
            .map_err(|e| format!("invalid keys-api JSON for '{slug}': {}", e.without_url()))?;
        let id = body
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("keys-api '{slug}' credential missing id"))?
            .to_owned();
        let name = body.get("name").and_then(Value::as_str).unwrap_or(&id).to_owned();
        let secret = body
            .pointer(&format!("/secrets/{secret_field}"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("keys-api '{slug}' credential missing secrets.{secret_field}"))?
            .to_owned();

        tracing::debug!(slug, key = %name, "acquired keys-api credential");
        Ok(KeyLease { id, slug: slug.to_owned(), secret })
    }

    fn spawn_report(&self, slug: &str, id: &str, status: &str, reason: Option<&str>) {
        let http = self.http.clone();
        let url = format!("{}/api/{slug}/{id}", self.base_url);
        let token = self.token.clone();
        let timeout = self.timeout;
        let status = status.to_owned();
        let reason = reason.map(|r| {
            let trimmed = r.trim();
            if trimmed.chars().count() > REASON_LIMIT {
                trimmed.chars().take(REASON_LIMIT).collect::<String>()
            } else {
                trimmed.to_owned()
            }
        });
        tokio::spawn(async move {
            let payload = StatusReport { status: &status, reason: reason.as_deref() };
            let res =
                http.patch(&url).bearer_auth(&token).json(&payload).timeout(timeout).send().await;
            if let Err(err) = res {
                tracing::debug!(%url, %err, "keys-api status report failed");
            }
        });
    }
}
