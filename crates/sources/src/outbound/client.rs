use super::Policy;
use reqwest::{
    Client, IntoUrl, Method, RequestBuilder, Response, Url,
    dns::{Addrs, Name, Resolve, Resolving},
    header::{HeaderName, HeaderValue},
};
use songbird::input::HttpEgressPolicy;
use std::{io, sync::Arc, time::Duration};

#[derive(Clone)]
struct Resolver {
    policy: Arc<Policy>,
    scope: Option<Url>,
}
impl Resolve for Resolver {
    fn resolve(&self, name: Name) -> Resolving {
        let guard = self.clone();
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((name.as_str(), 0)).await?;
            let mut checked = Vec::new();
            for addr in addresses {
                guard.policy.check_address(guard.scope.as_ref(), name.as_str(), addr.ip())?;
                checked.push(addr);
            }
            Ok(Box::new(checked.into_iter()) as Addrs)
        })
    }
}

#[derive(Clone)]
pub struct MediaClient(Arc<Clients>, Option<Duration>);
struct Clients {
    policy: Arc<Policy>,
    public: Client,
    scoped: Vec<(Url, Client)>,
}

impl MediaClient {
    pub(super) fn new(
        policy: Arc<Policy>,
        timeout: Duration,
        follow: bool,
        proxy: Option<&Url>,
    ) -> reqwest::Result<Self> {
        let build = |scope: Option<Url>| {
            let resolver = Resolver { policy: policy.clone(), scope: scope.clone() };
            let guard = policy.clone();
            let builder = Client::builder()
                .no_proxy()
                .referer(false)
                .connect_timeout(timeout.max(Duration::from_secs(10)))
                .read_timeout(timeout.max(Duration::from_secs(20)));
            let builder = match proxy.filter(|_| scope.is_none()) {
                Some(url) => builder.proxy(reqwest::Proxy::all(url.as_str())?),
                None => builder.dns_resolver(Arc::new(resolver)),
            };
            if !follow {
                return builder.redirect(reqwest::redirect::Policy::none()).build();
            }
            builder
                .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                    match guard.check_redirect(scope.as_ref(), attempt.previous(), attempt.url()) {
                        Ok(()) => attempt.follow(),
                        Err(e) => attempt.error(e),
                    }
                }))
                .build()
        };
        let public = build(None)?;
        let mut scoped = Vec::new();
        for (url, _) in &policy.origins {
            scoped.push((url.clone(), build(Some(url.clone()))?));
        }
        Ok(Self(Arc::new(Clients { public, scoped, policy }), (!follow).then_some(timeout)))
    }
    #[cfg(test)]
    pub(crate) fn fixture_loopback(addr: std::net::SocketAddr) -> Self {
        let mut config = super::MediaConfig::default();
        config.approved_origins.push(super::MediaOrigin {
            origin: format!("http://{addr}"),
            addresses: vec![super::Prefix(addr.ip(), 32)],
        });
        Self::new(Arc::new(Policy::new(&config).unwrap()), Duration::from_secs(5), false, None)
            .unwrap()
    }
    pub fn validate_url(&self, url: &Url) -> io::Result<()> {
        let scope = self.0.scoped.iter().find(|(u, _)| u.origin() == url.origin()).map(|(u, _)| u);
        self.0.policy.check_url(scope, url)
    }
    pub fn request(&self, method: Method, url: impl IntoUrl) -> MediaRequest {
        let builder = url.into_url().map_err(MediaError::from).and_then(|url| {
            if !url.username().is_empty() || url.password().is_some() {
                return Err(super::blocked(
                    "inline media credentials",
                    "Use separate provider credentials",
                )
                .into());
            }
            let builder = self.0.public.request(method, url);
            Ok(if let Some(timeout) = self.1 { builder.timeout(timeout) } else { builder })
        });
        MediaRequest { builder, clients: self.0.clone() }
    }
    pub(crate) fn for_hls(&self) -> Self {
        Self(self.0.clone(), None)
    }
    pub(crate) fn check_hls_redirect(&self, previous: &[Url], next: &Url) -> io::Result<()> {
        let scope = self
            .0
            .scoped
            .iter()
            .find(|(u, _)| previous.first().is_some_and(|p| p.origin() == u.origin()))
            .map(|(url, _)| url);
        self.0.policy.check_redirect(scope, previous, next)?;
        if previous.first().is_some_and(|p| p.origin() != next.origin())
            && self.0.scoped.iter().any(|(u, _)| u.origin() == next.origin())
        {
            return Err(super::blocked(
                "redirect to a scoped origin",
                "Request the approved origin directly",
            ));
        }
        Ok(())
    }
    pub fn get(&self, url: impl IntoUrl) -> MediaRequest {
        self.request(Method::GET, url)
    }
    pub fn head(&self, url: impl IntoUrl) -> MediaRequest {
        self.request(Method::HEAD, url)
    }
    pub fn post(&self, url: impl IntoUrl) -> MediaRequest {
        self.request(Method::POST, url)
    }
    pub fn patch(&self, url: impl IntoUrl) -> MediaRequest {
        self.request(Method::PATCH, url)
    }
}
pub struct MediaRequest {
    builder: Result<RequestBuilder, MediaError>,
    clients: Arc<Clients>,
}
#[derive(Debug, thiserror::Error)]
pub enum MediaError {
    #[error(transparent)]
    Transport(#[from] reqwest::Error),
    #[error(transparent)]
    Denied(#[from] io::Error),
}

impl MediaRequest {
    pub fn header(mut self, key: impl TryInto<HeaderName>, val: impl TryInto<HeaderValue>) -> Self {
        self.builder = match (key.try_into(), val.try_into()) {
            (Ok(k), Ok(v)) => self.builder.map(|b| b.header(k, v)),
            _ => Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid HTTP header").into()),
        };
        self
    }
    pub fn body(mut self, body: impl Into<reqwest::Body>) -> Self {
        self.builder = self.builder.map(|b| b.body(body));
        self
    }
    pub fn json<T: serde::Serialize + ?Sized>(mut self, value: &T) -> Self {
        self.builder = self.builder.map(|b| b.json(value));
        self
    }
    pub fn bearer_auth(mut self, token: impl std::fmt::Display) -> Self {
        self.builder = self.builder.map(|b| b.bearer_auth(token));
        self
    }
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.builder = self.builder.map(|b| b.timeout(timeout));
        self
    }
    pub async fn send(self) -> Result<Response, MediaError> {
        let request = self.builder?.build()?;
        let url = request.url();
        let (scope, client) = self
            .clients
            .scoped
            .iter()
            .find(|(u, _)| u.origin() == url.origin())
            .map_or((None, &self.clients.public), |(u, c)| (Some(u), c));
        self.clients.policy.check_url(scope, url)?;
        client.execute(request).await.map_err(|e| MediaError::Transport(e.without_url()))
    }
}

#[cfg(test)]
impl MediaClient {
    pub(crate) fn fixture_transport(public: Client) -> Self {
        Self(
            Arc::new(Clients {
                public,
                scoped: Vec::new(),
                policy: Arc::new(Policy::new(&Default::default()).unwrap()),
            }),
            None,
        )
    }
}
