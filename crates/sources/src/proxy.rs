use std::collections::HashMap;
use std::time::Duration;

use reqwest::Url;
use serde::Deserialize;

use crate::outbound::{MediaConfig, valid_origin};
use crate::{SourceConfigError, SourceContext, SourcesConfig};

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Proxy {
    enabled: Option<bool>,
    url: String,
    username: String,
    password: String,
}

fn invalid() -> SourceConfigError {
    SourceConfigError::new(
        "proxy",
        "expected an HTTP(S) proxy origin and optional separate username/password",
    )
}

impl Proxy {
    fn parse(value: &serde_json::Value) -> Result<Self, SourceConfigError> {
        serde_json::from_value(value.clone()).map_err(|_| invalid())
    }

    fn endpoint(&self) -> Result<Url, SourceConfigError> {
        let mut url = Url::parse(self.url.trim()).map_err(|_| invalid())?;
        if !valid_origin(&url)
            || !matches!(url.scheme(), "http" | "https")
            || (self.username.is_empty() && !self.password.is_empty())
        {
            return Err(invalid());
        }
        if !self.username.is_empty() {
            url.set_username(&self.username).map_err(|()| invalid())?;
            url.set_password(Some(&self.password)).map_err(|()| invalid())?;
        }
        Ok(url)
    }
}

pub(crate) fn contexts(
    cfg: &SourcesConfig,
    timeout: Duration,
    media: &MediaConfig,
) -> Result<HashMap<String, SourceContext>, SourceConfigError> {
    let mut contexts = HashMap::new();
    let shared = cfg.extra.get("proxy").map(Proxy::parse).transpose()?.unwrap_or_default();
    let shared = if shared.enabled == Some(true) {
        Some(SourceContext::with_proxy(timeout, media, Some(shared.endpoint()?))?)
    } else {
        None
    };
    for (name, options) in &cfg.extra {
        let Some(value) = options.get("proxy") else { continue };
        let proxy = Proxy::parse(value)?;
        // Existing per-source proxy tables used a URL alone to opt in.
        if !proxy.enabled.unwrap_or(!proxy.url.is_empty()) {
            continue;
        }
        let context = if proxy.url.is_empty() {
            if !proxy.username.is_empty() || !proxy.password.is_empty() {
                return Err(invalid());
            }
            shared.clone().ok_or_else(|| {
                SourceConfigError::new("proxy", "enable sources.proxy or set the source proxy URL")
            })?
        } else {
            SourceContext::with_proxy(timeout, media, Some(proxy.endpoint()?))?
        };
        contexts.insert(name.clone(), context);
    }
    Ok(contexts)
}

#[cfg(test)]
#[tokio::test]
async fn source_routes_cover_metadata_hls_and_playback() {
    use serde_json::json;
    use songbird::input::{Compose, HttpRequest};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    let shared = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let own = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mut cfg: SourcesConfig = serde_json::from_value(json!({
        "proxy": {"enabled": true, "url": format!("http://{}",shared.local_addr().unwrap()), "username": "test", "password": "test"},
        "spotify": {"proxy": {"enabled":true}},
        "deezer": {"proxy": {"enabled":true, "url":format!("http://{}",own.local_addr().unwrap())}},
        "http": {"proxy": {"enabled":false}}
    })).unwrap();
    let routes = contexts(&cfg, Duration::from_secs(2), &MediaConfig::default()).unwrap();
    assert!(!routes.contains_key("http"));
    let serve = |listener: TcpListener, auth: bool| async move {
        let (socket, _) =
            tokio::time::timeout(Duration::from_secs(3), listener.accept()).await.unwrap().unwrap();
        let mut reader = BufReader::new(socket);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            assert!(reader.read_line(&mut request).await.unwrap() > 0);
        }
        assert!(request.starts_with("GET http://audio.example/test "));
        assert_eq!(request.to_lowercase().contains("proxy-authorization: basic "), auth);
        reader
            .get_mut()
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1\r\nConnection: close\r\n\r\na")
            .await
            .unwrap();
        listener
    };
    let url = "http://audio.example/test";
    let ctx = &routes["spotify"];
    let (shared, response) = tokio::join!(serve(shared, true), ctx.http().get(url).send());
    response.unwrap();
    let (_, response) =
        tokio::join!(serve(own, false), routes["deezer"].no_redirect.for_hls().get(url).send());
    response.unwrap();
    let mut stream =
        HttpRequest::with_client_headers(ctx.sb_http(), url.into(), [("Accept", "audio/*")]);
    let (_, response) = tokio::join!(serve(shared, true), stream.create_async());
    response.unwrap();
    cfg.extra.insert("proxy".into(), json!({"enabled":false}));
    assert!(contexts(&cfg, Duration::from_secs(2), &MediaConfig::default()).is_err());
}
