use std::io;
use std::net::{IpAddr, SocketAddr};

use reqwest::Url;
use serde::Deserialize;
use songbird::VoiceEgressPolicy;

use super::{Prefix, blocked, forbidden, public};

const EXCEPTION: &str = "For a trusted gateway add its WSS origin, addresses and udpAddresses under [[kairo.outbound.voice.customGateways]]";

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct VoiceConfig {
    custom_gateways: Vec<Gateway>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Gateway {
    origin: String,
    #[serde(default)]
    addresses: Vec<Prefix>,
    #[serde(default)]
    udp_addresses: Vec<Prefix>,
}

#[derive(Default)]
pub struct VoicePolicy {
    gateways: Vec<(Url, Gateway)>,
}

impl VoicePolicy {
    pub fn new(config: &VoiceConfig) -> Result<Self, &'static str> {
        let mut policy = Self::default();
        for gateway in &config.custom_gateways {
            let url = Url::parse(&gateway.origin).map_err(|_| "invalid voice gateway origin")?;
            if !valid_origin(&url) || url.query().is_some() || policy.gateway(&url).is_some() {
                return Err(
                    "voice gateway must be a unique WSS origin without credentials, path or query",
                );
            }
            policy.gateways.push((url, gateway.clone()));
        }
        Ok(policy)
    }

    /// Return the authority only. The driver adds WSS and its own gateway version.
    pub fn normalize_endpoint<'a>(&self, endpoint: &'a str) -> io::Result<&'a str> {
        let invalid = || {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected a voice host with optional port or a WSS origin",
            )
        };
        let endpoint = endpoint.trim();
        let endpoint = match endpoint.split_once("://") {
            Some((scheme, host)) if scheme.eq_ignore_ascii_case("wss") => host,
            Some(_) => return Err(invalid()),
            None => endpoint,
        };
        let host = match endpoint.split_once('?') {
            Some((host, query)) if valid_version(query) => host,
            Some(_) => return Err(invalid()),
            None => endpoint,
        };
        let host = host.strip_suffix('/').unwrap_or(host);
        if host.is_empty()
            || host.ends_with(':')
            || host.contains(['/', '\\', '@', '#', '%'])
            || host.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(invalid());
        }
        let version = songbird::constants::VOICE_GATEWAY_VERSION;
        let url = Url::parse(&format!("wss://{host}/?v={version}")).map_err(|_| invalid())?;
        if url.port() == Some(0) {
            return Err(invalid());
        }
        self.check_gateway(&url)?;
        Ok(host)
    }

    fn gateway(&self, url: &Url) -> Option<&Gateway> {
        self.gateways
            .iter()
            .find_map(|(origin, gateway)| (origin.origin() == url.origin()).then_some(gateway))
    }
}

fn valid_version(query: &str) -> bool {
    query.strip_prefix("v=").is_some_and(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))
}

fn valid_origin(url: &Url) -> bool {
    url.scheme() == "wss"
        && url.host().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.path() == "/"
        && url.fragment().is_none()
}

fn discord_host(host: &str) -> bool {
    host == "discord.media"
        || host.strip_suffix(".discord.media").is_some_and(|prefix| {
            prefix.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
            })
        })
}

fn allowed(ip: IpAddr, exceptions: Option<&[Prefix]>) -> bool {
    let ip = ip.to_canonical();
    public(ip)
        || (!forbidden(ip)
            && exceptions.is_some_and(|ranges| ranges.iter().any(|range| range.contains(ip))))
}

impl VoiceEgressPolicy for VoicePolicy {
    fn check_gateway(&self, url: &Url) -> io::Result<()> {
        if !valid_origin(url) || !url.query().is_some_and(valid_version) {
            return Err(blocked(
                "voice gateway requires WSS and a bare host with optional port",
                "use the host from the voice server update without a scheme or path",
            ));
        }
        if !url.host_str().is_some_and(discord_host) && self.gateway(url).is_none() {
            return Err(blocked("voice gateway host is outside discord.media", EXCEPTION));
        }
        Ok(())
    }

    fn check_gateway_address(&self, url: &Url, ip: IpAddr) -> io::Result<()> {
        if !allowed(ip, self.gateway(url).map(|gateway| gateway.addresses.as_slice())) {
            return Err(blocked("voice gateway resolved to a non-public address", EXCEPTION));
        }
        Ok(())
    }

    fn check_udp(&self, url: &Url, addr: SocketAddr) -> io::Result<()> {
        if addr.port() == 0 {
            return Err(blocked(
                "invalid voice UDP port",
                "use a gateway advertising a nonzero UDP port",
            ));
        }
        if !allowed(addr.ip(), self.gateway(url).map(|gateway| gateway.udp_addresses.as_slice())) {
            return Err(blocked("non-public voice UDP destination", EXCEPTION));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn endpoint_normalization_preserves_the_gateway_boundary() {
        let policy = VoicePolicy::default();
        for endpoint in
            ["eu.discord.media:443", "wss://eu.discord.media:443/", "eu.discord.media:443/?v=8"]
        {
            assert_eq!(policy.normalize_endpoint(endpoint).unwrap(), "eu.discord.media:443");
        }
        for endpoint in [
            "ws://eu.discord.media",
            "user@eu.discord.media",
            "eu.discord.media/path",
            "eu.discord.media/?v=8&x=1",
            "eu.discord.media#x",
            "eu.discord.media:0",
            "127.0.0.1",
            "wss://eu.discord.media.example",
            "wss://eu.discord.media/../",
        ] {
            assert!(policy.normalize_endpoint(endpoint).is_err(), "{endpoint}");
        }
    }

    #[test]
    fn voice_gateway_requires_wss_and_complete_dns_labels() {
        let policy = VoicePolicy::default();
        for endpoint in ["wss://discord.media", "wss://eu.voice.discord.media:8443"] {
            let url = Url::parse(&format!("{endpoint}/?v=8")).unwrap();
            policy.check_gateway(&url).unwrap();
        }
        for endpoint in [
            "ws://discord.media",
            "wss://evil-discord.media",
            "wss://discord.media.example",
            "wss://a..discord.media",
            "wss://user@discord.media",
            "wss://discord.media/path",
        ] {
            let url = Url::parse(&format!("{endpoint}/?v=8")).unwrap();
            assert!(policy.check_gateway(&url).is_err());
        }
    }

    #[test]
    fn private_voice_exceptions_are_scoped_to_origin_and_transport() {
        let config = serde_json::from_value(serde_json::json!({
            "customGateways": [{
                "origin": "wss://gateway.example:8443",
                "addresses": ["10.0.0.1/32"],
                "udpAddresses": ["10.0.1.0/24"]
            }]
        }))
        .unwrap();
        let policy = VoicePolicy::new(&config).unwrap();
        let mut gateway = Url::parse("wss://gateway.example:8443/?v=8").unwrap();
        let ws = "10.0.0.1".parse().unwrap();
        let udp = "10.0.1.2:5000".parse().unwrap();
        policy.check_gateway(&gateway).unwrap();
        policy.check_gateway_address(&gateway, ws).unwrap();
        policy.check_udp(&gateway, udp).unwrap();
        assert!(policy.check_udp(&gateway, SocketAddr::new(ws, 5000)).is_err());
        assert!(policy.check_gateway_address(&gateway, udp.ip()).is_err());
        gateway.set_port(Some(443)).unwrap();
        assert!(policy.check_gateway(&gateway).is_err());
        assert!(policy.check_gateway_address(&gateway, ws).is_err());
        assert!(policy.check_udp(&gateway, udp).is_err());
    }

    #[test]
    fn voice_policy_checks_udp_discovery_destination() {
        let policy = VoicePolicy::default();
        let gateway = Url::parse("wss://us.discord.media/?v=8").unwrap();
        policy.check_udp(&gateway, "8.8.8.8:5000".parse().unwrap()).unwrap();
        for addr in ["[::ffff:127.0.0.1]:1", "10.0.0.1:1000", "8.8.8.8:0"] {
            assert!(policy.check_udp(&gateway, addr.parse().unwrap()).is_err());
        }
        assert!(policy.check_gateway_address(&gateway, "10.0.0.1".parse().unwrap()).is_err());
    }
}
