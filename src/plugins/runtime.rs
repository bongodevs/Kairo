use crate::utils::locked;
use kairo_plugin_api::{
    Failure, HttpRequest, HttpResponse, MAX_MESSAGE,
    host::{Http, Instance},
};
use kairo_sources::outbound::MediaClient;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::Semaphore,
    time::{Instant, timeout},
};

pub(super) struct Host {
    pub client: Option<MediaClient>,
    pub timeout: Duration,
}

impl Http for Host {
    async fn send(&self, input: HttpRequest) -> Result<HttpResponse, String> {
        let client = self.client.as_ref().ok_or("HTTP capability denied")?;
        timeout(self.timeout, async {
            let method = match input.method.as_str() {
                "GET" => reqwest::Method::GET,
                "POST" => reqwest::Method::POST,
                "HEAD" => reqwest::Method::HEAD,
                _ => return Err("unsupported HTTP method".into()),
            };
            let mut request = client.request(method, input.url);
            for (name, value) in input.headers {
                request = request.header(name, value);
            }
            if let Some(body) = input.body {
                request = request.body(body);
            }
            let mut response = request.send().await.map_err(|e| e.to_string())?;
            let headers = response
                .headers()
                .iter()
                .filter_map(|(name, value)| {
                    Some((name.to_string(), value.to_str().ok()?.to_owned()))
                })
                .collect();
            let mut bytes = Vec::new();
            while let Some(chunk) =
                response.chunk().await.map_err(|e| e.without_url().to_string())?
            {
                if chunk.len() > MAX_MESSAGE - bytes.len() {
                    return Err("HTTP body too large".into());
                }
                bytes.extend_from_slice(&chunk);
            }
            Ok(HttpResponse {
                status: response.status().as_u16(),
                headers,
                body: String::from_utf8(bytes).map_err(|e| e.to_string())?,
            })
        })
        .await
        .map_err(|_| "HTTP timeout")?
    }
}

const LIMIT: u32 = 16;

pub(super) struct Runtime {
    instance: Mutex<Option<Arc<Instance>>>,
    calls: Semaphore,
    health: Mutex<Health>,
}

impl Runtime {
    pub fn new(instance: Instance) -> Self {
        Self {
            instance: Mutex::new(Some(Arc::new(instance))),
            calls: Semaphore::new(LIMIT as usize),
            health: Mutex::default(),
        }
    }
    pub async fn call<T>(
        &self,
        f: impl AsyncFnOnce(&Instance) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let _permit =
            self.calls.try_acquire().map_err(|_| Failure::Unavailable("plugin busy".into()))?;
        let instance = locked(&self.instance)
            .clone()
            .ok_or_else(|| Failure::Unavailable("plugin stopped".into()))?;
        let probe = locked(&self.health).enter()?;
        let mut attempt = Attempt { health: &self.health, probe, failed: true };
        let result = timeout(Duration::from_secs(15), f(&instance))
            .await
            .unwrap_or_else(|_| Err(Failure::Unavailable("plugin timeout".into())));
        attempt.failed = matches!(result, Err(Failure::Unavailable(_)));
        result
    }
    pub async fn stop(&self) {
        let Ok(_drain) = self.calls.acquire_many(LIMIT).await else { return };
        self.calls.close();
        let instance = locked(&self.instance).take();
        let _ = tokio::task::spawn_blocking(move || drop(instance)).await;
    }
}

#[derive(Default)]
struct Health {
    failures: u8,
    until: Option<Instant>,
    probing: bool,
}

impl Health {
    fn enter(&mut self) -> Result<bool, Failure> {
        if self.probing || self.until.is_some_and(|t| Instant::now() < t) {
            return Err(Failure::Unavailable("plugin circuit open".into()));
        }
        self.probing = self.until.is_some();
        Ok(self.probing)
    }
    fn finish(&mut self, probe: bool, failed: bool) {
        if !probe && self.until.is_some() {
            return;
        }
        if !failed {
            *self = Self::default();
            return;
        }
        self.probing = false;
        self.failures = self.failures.saturating_add(1);
        if self.failures >= 5 {
            self.until = Some(Instant::now() + Duration::from_secs(10));
        }
    }
}

// A cancelled probe must release the half-open circuit.
struct Attempt<'a> {
    health: &'a Mutex<Health>,
    probe: bool,
    failed: bool,
}
impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        locked(self.health).finish(self.probe, self.failed);
    }
}

#[test]
fn one_probe_restores_service() {
    let mut h = Health::default();
    for _ in 0..5 {
        assert!(h.enter().is_ok());
        h.finish(false, true)
    }
    assert!(h.enter().is_err());
    h.until = Some(Instant::now());
    assert!(h.enter().unwrap());
    assert!(h.enter().is_err());
    h.finish(true, false);
    assert!(!h.enter().unwrap());
}
