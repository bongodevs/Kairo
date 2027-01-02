mod client;
mod voice;
pub use client::MediaClient;
pub use voice::{VoiceConfig, VoicePolicy};

use reqwest::Url;
use serde::Deserialize;
use songbird::input::HttpEgressPolicy;
use std::{io, net::IpAddr};

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct OutboundConfig {
    pub media: MediaConfig,
    pub voice: VoiceConfig,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(default, rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaConfig {
    pub max_redirects: usize,
    pub approved_origins: Vec<MediaOrigin>,
}
impl Default for MediaConfig {
    fn default() -> Self {
        Self { max_redirects: 5, approved_origins: Vec::new() }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MediaOrigin {
    pub origin: String,
    pub addresses: Vec<Prefix>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "String")]
pub struct Prefix(IpAddr, u8);

impl TryFrom<String> for Prefix {
    type Error = &'static str;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        let (addr, mask) = s.split_once('/').map_or((s.as_str(), None), |(a, b)| (a, Some(b)));
        let ip: IpAddr = addr.parse().map_err(|_| "invalid outbound address")?;
        let bits = if ip.is_ipv4() { 32 } else { 128 };
        let len = mask.map(str::parse).transpose().map_err(|_| "invalid prefix")?.unwrap_or(bits);
        if len == 0 || len > bits {
            return Err("invalid outbound prefix length");
        }
        Ok(Self(ip, len))
    }
}
impl Prefix {
    fn contains(&self, ip: IpAddr) -> bool {
        match (self.0, ip.to_canonical()) {
            (IpAddr::V4(a), IpAddr::V4(b)) => {
                (u32::from(a) ^ u32::from(b)).leading_zeros() >= u32::from(self.1)
            }
            (IpAddr::V6(a), IpAddr::V6(b)) => {
                (u128::from(a) ^ u128::from(b)).leading_zeros() >= u32::from(self.1)
            }
            _ => false,
        }
    }
}

fn public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => !matches!(
            a.octets(),
            [0 | 10 | 127 | 224..=255, ..]
                | [100, 64..=127, ..]
                | [169, 254, ..]
                | [172, 16..=31, ..]
                | [192, 0, 0 | 2, _]
                | [192, 88, 99, _]
                | [192, 168, ..]
                | [198, 18 | 19, ..]
                | [198, 51, 100, _]
                | [203, 0, 113, _]
                | [168, 63, 129, 16]
        ),
        IpAddr::V6(a) => {
            matches!(a.segments(), [0x2000..=0x3fff, ..])
                && !matches!(
                    a.segments(),
                    [0x2001, 0..=0x1ff | 0xdb8, ..] | [0x2002, ..] | [0x3fff, 0..=0xfff, ..]
                )
        }
    }
}
fn forbidden(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(a) => {
            !(a.is_private()
                || a.is_loopback()
                || matches!(a.octets(), [100, 64..=127, ..])
                || public(ip))
                || a.octets() == [100, 100, 100, 200]
        }
        IpAddr::V6(a) => {
            !(a.is_unique_local() || a.is_loopback() || public(ip))
                || a.segments() == [0xfd00, 0xec2, 0, 0, 0, 0, 0, 0x254]
        }
    }
}
pub(crate) fn blocked(reason: &'static str, hint: &'static str) -> io::Error {
    tracing::warn!(reason, hint, "outbound request blocked");
    io::Error::new(io::ErrorKind::PermissionDenied, reason)
}

const MEDIA_HINT: &str = "For trusted private media add the exact origin and addresses under [[kairo.outbound.media.approvedOrigins]]";
#[derive(Debug)]
struct Policy {
    max: usize,
    origins: Vec<(Url, Vec<Prefix>)>,
}
impl Policy {
    fn new(config: &MediaConfig) -> Result<Self, &'static str> {
        let mut origins = Vec::new();
        for entry in &config.approved_origins {
            let url = Url::parse(&entry.origin).map_err(|_| "invalid media origin")?;
            if !valid_origin(&url)
                || !matches!(url.scheme(), "http" | "https")
                || entry.addresses.is_empty()
                || origins
                    .iter()
                    .any(|(other, _): &(Url, Vec<Prefix>)| other.origin() == url.origin())
            {
                return Err("expected a distinct HTTP(S) origin with addresses");
            }
            origins.push((url, entry.addresses.clone()));
        }
        Ok(Self { max: config.max_redirects, origins })
    }
}
pub(crate) fn valid_origin(url: &Url) -> bool {
    url.has_host()
        && url.path() == "/"
        && url.query().is_none()
        && url.fragment().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.port() != Some(0)
}

impl HttpEgressPolicy for Policy {
    fn check_url(&self, scope: Option<&Url>, url: &Url) -> io::Result<()> {
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.port() == Some(0)
        {
            return Err(blocked(
                "invalid media destination",
                "Use HTTP(S) without inline credentials and a nonzero port",
            ));
        }
        let host = url
            .host_str()
            .ok_or_else(|| blocked("missing media host", "Supply a complete HTTP(S) URL"))?;
        if let Ok(ip) = host.trim_matches(['[', ']']).parse() {
            self.check_address(scope.filter(|s| s.origin() == url.origin()), host, ip)?;
        }
        Ok(())
    }

    fn check_address(&self, scope: Option<&Url>, host: &str, ip: IpAddr) -> io::Result<()> {
        if public(ip) {
            return Ok(());
        }
        if forbidden(ip) {
            return Err(blocked(
                "reserved media address",
                "Use a routable media server. This address cannot be exempted",
            ));
        }
        if scope.is_some_and(|url| {
            url.host_str() == Some(host)
                && self.origins.iter().any(|(o, nets)| {
                    o.origin() == url.origin() && nets.iter().any(|n| n.contains(ip))
                })
        }) {
            return Ok(());
        }
        Err(blocked("non-public media address", MEDIA_HINT))
    }

    fn check_redirect(&self, scope: Option<&Url>, previous: &[Url], next: &Url) -> io::Result<()> {
        if previous.len() > self.max {
            return Err(blocked("too many redirects", "Check kairo.outbound.media.maxRedirects"));
        }
        if previous.last().is_some_and(|u| u.scheme() == "https" && next.scheme() != "https") {
            return Err(blocked("HTTPS downgrade", "Use HTTPS throughout the redirect chain"));
        }
        if scope.is_some_and(|s| s.host_str() == next.host_str() && s.origin() != next.origin()) {
            return Err(blocked(
                "redirect changes scoped media origin",
                "Request the new origin directly and configure approvedOrigins for private media",
            ));
        }
        self.check_url(scope, next)
    }
}

pub(crate) fn context(
    timeout: std::time::Duration,
    config: &MediaConfig,
    proxy: Option<&Url>,
) -> Result<(MediaClient, MediaClient, songbird::input::HttpClient), crate::SourceConfigError> {
    use crate::SourceConfigError;
    use std::sync::Arc;
    let _ = rustls_rustcrypto::provider().install_default();
    let policy =
        Arc::new(Policy::new(config).map_err(|reason| SourceConfigError::new("outbound", reason))?);
    let build_error = || SourceConfigError::new("outbound", "could not build media transport");
    let origins = policy.origins.iter().map(|(u, _)| u.clone()).collect();
    let playback =
        songbird::input::HttpClient::with_policy_and_proxy(timeout, policy.clone(), origins, proxy)
            .map_err(|_| build_error())?;
    Ok((
        MediaClient::new(policy.clone(), timeout, true, proxy).map_err(|_| build_error())?,
        MediaClient::new(policy, timeout, false, proxy).map_err(|_| build_error())?,
        playback,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exceptions_require_both_origin_and_address() {
        let cfg:MediaConfig=serde_json::from_value(serde_json::json!({"approvedOrigins":[{"origin":"https://music.example:9090","addresses":["10.2.0.0/16"]}]})).unwrap();
        let policy = Policy::new(&cfg).unwrap();
        let scope = &policy.origins[0].0;
        let ip = "10.2.1.3".parse().unwrap();
        policy.check_address(Some(scope), "music.example", ip).unwrap();
        assert!(policy.check_address(None, "music.example", ip).is_err());
        assert!(policy.check_address(Some(scope), "other.example", ip).is_err());
        for addr in [
            "10.3.0.1",
            "::ffff:127.0.0.1",
            "fe80::1",
            "fd00::1",
            "192.0.2.4",
            "169.254.169.254",
            "::",
            "224.0.0.1",
            "2001:db8::2",
        ] {
            assert!(
                policy.check_address(Some(scope), "music.example", addr.parse().unwrap()).is_err()
            );
        }
        for next in ["https://music.example:9091", "https://127.0.0.1", "http://8.8.8.8:9999"] {
            assert!(
                policy
                    .check_redirect(
                        Some(scope),
                        std::slice::from_ref(scope),
                        &Url::parse(next).unwrap()
                    )
                    .is_err()
            );
        }
        let public = Url::parse("https://8.8.8.8:65535").unwrap();
        policy.check_redirect(None, &vec![public.clone(); 5], &public).unwrap();
        assert!(policy.check_redirect(None, &vec![public.clone(); 6], &public).is_err());
    }
}
