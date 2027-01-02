use reqwest::Url;

#[derive(Clone, Default)]
pub(super) struct Headers {
    source: Option<Url>,
    values: Vec<(String, String)>,
    pub cookies: Vec<Cookie>,
}

impl Headers {
    pub fn new(url: &str, values: Vec<(String, String)>) -> Self {
        Self { source: Url::parse(url).ok(), values, cookies: Vec::new() }
    }
    pub fn for_url(&self, url: &Url) -> impl Iterator<Item = (&str, &str)> {
        let same = self.source.as_ref().is_some_and(|u| u.origin() == url.origin());
        self.values
            .iter()
            .filter(move |(name, _)| {
                same || name.eq_ignore_ascii_case("user-agent")
                    || name.eq_ignore_ascii_case("accept")
            })
            .map(|(k, v)| (k.as_str(), v.as_str()))
    }
}

#[derive(Clone)]
pub(crate) struct Cookie {
    pair: String,
    domain: String,
    host_only: bool,
    path: String,
}

fn is_nicovideo_domain(domain: &str) -> bool {
    domain == "nicovideo.jp" || domain.ends_with(".nicovideo.jp")
}

fn domain_matches(host: &str, domain: &str) -> bool {
    host == domain || host.strip_suffix(domain).is_some_and(|p| p.ends_with('.'))
}

impl Cookie {
    pub(crate) fn parse(source: &Url, raw: &str) -> Option<Self> {
        let host = source.host_str()?.to_ascii_lowercase();
        if source.scheme() != "https" || !is_nicovideo_domain(&host) {
            return None;
        }
        let mut parts = raw.split(';').map(str::trim);
        let pair = parts.next()?;
        let (name, value) = pair.split_once('=')?;
        if name.is_empty() || value.is_empty() {
            return None;
        }
        let mut domain = host.clone();
        let mut host_only = true;
        let mut path = source
            .path()
            .rsplit_once('/')
            .map(|(p, _)| p)
            .filter(|p| !p.is_empty())
            .unwrap_or("/")
            .to_owned();
        for attr in parts {
            let Some((key, value)) = attr.split_once('=') else { continue };
            if key.eq_ignore_ascii_case("domain") {
                domain = value.trim_start_matches('.').to_ascii_lowercase();
                if !is_nicovideo_domain(&domain) || !domain_matches(&host, &domain) {
                    return None;
                }
                host_only = false;
            } else if key.eq_ignore_ascii_case("path") && value.starts_with('/') {
                path = value.to_owned();
            } else if key.eq_ignore_ascii_case("max-age")
                && value.parse::<i64>().is_ok_and(|v| v <= 0)
            {
                return None;
            }
        }
        Some(Self { pair: pair.to_owned(), domain, host_only, path })
    }

    pub(crate) fn header(cookies: &[Self], url: &Url) -> Option<String> {
        if url.scheme() != "https" {
            return None;
        }
        let host = url.host_str()?.to_ascii_lowercase();
        let pairs: Vec<_> = cookies
            .iter()
            .filter(|c| {
                let domain = host == c.domain || (!c.host_only && domain_matches(&host, &c.domain));
                domain
                    && url.path().strip_prefix(&c.path).is_some_and(|rest| {
                        rest.is_empty() || rest.starts_with('/') || c.path.ends_with('/')
                    })
            })
            .map(|c| c.pair.as_str())
            .collect();
        (!pairs.is_empty()).then(|| pairs.join("; "))
    }
}
