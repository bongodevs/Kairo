// Keep only the public routing contract so missing plugins cannot fall through to HTTP.
use regex::Regex;
use std::sync::LazyLock;

pub const JIOSAAVN: &str = "jiosaavn";
pub const HOST: &str = "www.jiosaavn.com";
const PREVIEW: &str = "jsprev:";
pub const PREFIXES: [&str; 4] = ["jssearch:", "jiosaavn:", "jsrec:", PREVIEW];
pub(crate) const MISSING: &str = "JioSaavn requires the sources plugin. Install sources.kai, enable the sources entry with [plugin.config.jiosaavn] and restart Kairo.";

pub fn matches_jiosaavn(id: &str) -> bool {
    static ITEM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^https://www\.jiosaavn\.com/(album|featured|song|s/playlist|artist)/[^/?#]+/[A-Za-z0-9_,\-]+(?:[?#].*)?$")
            .unwrap_or_else(|_| unreachable!("valid JioSaavn route"))
    });
    let id = id.strip_prefix(PREVIEW).unwrap_or(id);
    PREFIXES.iter().any(|&p| p != PREVIEW && id.strip_prefix(p).is_some_and(|s| !s.is_empty()))
        || (id.starts_with("https://www.jiosaavn.com/") && ITEM.is_match(id))
}
