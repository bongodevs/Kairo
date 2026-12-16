use std::sync::LazyLock;

use regex::Regex;

const PREVIEW_PREFIX: &str = "jsprev:";
const SEARCH_PREFIX: &str = "jssearch:";
const SOURCE_PREFIX: &str = "jiosaavn:";
const RECOMMENDATIONS_PREFIX: &str = "jsrec:";

static ITEM_URL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(
        r"^https://www\.jiosaavn\.com/(album|featured|song|s/playlist|artist)/[^/?#]+/([A-Za-z0-9_,\-]+)(?:[?#].*)?$",
    )
    .ok()
});

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Route {
    pub(super) kind: RouteKind,
    pub(super) preview: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum RouteKind {
    Search(String),
    Recommendations(String),
    Song(String),
    Album(String),
    Playlist(String),
    Artist(String),
}

pub(super) fn matches(identifier: &str) -> bool {
    route(identifier).is_some()
}

pub(super) fn route(identifier: &str) -> Option<Route> {
    if let Some(inner) = identifier.strip_prefix(PREVIEW_PREFIX) {
        let mut parsed = route_inner(inner)?;
        parsed.preview = true;
        return Some(parsed);
    }
    route_inner(identifier)
}

fn route_inner(identifier: &str) -> Option<Route> {
    for prefix in [SEARCH_PREFIX, SOURCE_PREFIX] {
        if let Some(query) = identifier.strip_prefix(prefix).filter(|q| !q.is_empty()) {
            return Some(Route { kind: RouteKind::Search(query.to_owned()), preview: false });
        }
    }
    if let Some(id) = identifier.strip_prefix(RECOMMENDATIONS_PREFIX).filter(|id| !id.is_empty()) {
        return Some(Route { kind: RouteKind::Recommendations(id.to_owned()), preview: false });
    }
    let captures = ITEM_URL.as_ref()?.captures(identifier)?;
    let kind = captures.get(1)?.as_str();
    let id = captures.get(2)?.as_str().to_owned();
    let kind = match kind {
        "song" => RouteKind::Song(id),
        "album" => RouteKind::Album(id),
        "artist" => RouteKind::Artist(id),
        "featured" | "s/playlist" => RouteKind::Playlist(id),
        _ => return None,
    };
    Some(Route { kind, preview: false })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_cover_prefixes_previews_and_urls() {
        assert_eq!(
            route("jssearch:apna bana"),
            Some(Route { kind: RouteKind::Search("apna bana".into()), preview: false })
        );
        assert_eq!(
            route("jiosaavn:apna bana"),
            Some(Route { kind: RouteKind::Search("apna bana".into()), preview: false })
        );
        assert_eq!(
            route("jsprev:jssearch:apna"),
            Some(Route { kind: RouteKind::Search("apna".into()), preview: true })
        );
        assert_eq!(
            route("jsrec:song-1"),
            Some(Route { kind: RouteKind::Recommendations("song-1".into()), preview: false })
        );
        assert_eq!(
            route("https://www.jiosaavn.com/song/apna-bana-le/ATIfejZ9bWw"),
            Some(Route { kind: RouteKind::Song("ATIfejZ9bWw".into()), preview: false })
        );
        assert_eq!(
            route("https://www.jiosaavn.com/album/bhediya/wSM2AOubajk?x=1"),
            Some(Route { kind: RouteKind::Album("wSM2AOubajk".into()), preview: false })
        );
        assert_eq!(
            route("https://www.jiosaavn.com/s/playlist/demo/list-id"),
            Some(Route { kind: RouteKind::Playlist("list-id".into()), preview: false })
        );
        assert_eq!(
            route("jsprev:https://www.jiosaavn.com/artist/demo/artist-id"),
            Some(Route { kind: RouteKind::Artist("artist-id".into()), preview: true })
        );
    }

    #[test]
    fn routes_reject_foreign_hosts_and_bad_ids() {
        assert!(route("https://example.test/song/apna/id").is_none());
        assert!(route("http://www.jiosaavn.com/song/apna/id").is_none());
        assert!(route("https://jiosaavn.com/song/apna/id").is_none());
        assert!(route("https://www.jiosaavn.com/song/apna/bad id").is_none());
        assert!(route("https://www.jiosaavn.com/unknown/apna/id").is_none());
        assert!(route("not a route").is_none());
    }
}
