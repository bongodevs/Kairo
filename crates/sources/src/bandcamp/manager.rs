use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::{Track, UNKNOWN_AUTHOR};
use serde::Deserialize;
use serde_json::{Value, json};
use songbird::input::Input;

use super::model::{self, SOURCE, USER_AGENT};
use super::router::{self, RouteKind};
use crate::common::{load_error, playlist_with_meta};
use crate::config::SourcesConfig;
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const SEARCH_API: &str = "https://bandcamp.com/api/bcsearch_public_api/1/autocomplete_elastic";

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct BandcampOptions {
    allow_search: bool,
    search_limit: usize,
}

impl Default for BandcampOptions {
    fn default() -> Self {
        Self { allow_search: true, search_limit: 10 }
    }
}

pub struct BandcampSource {
    client: crate::outbound::MediaClient,
    allow_search: bool,
    search_limit: usize,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<BandcampSource> {
    let (_, opts) = cfg.provider::<BandcampOptions>(SOURCE)?;
    tracing::info!("bandcamp source ready");
    Some(BandcampSource {
        client: ctx.http().clone(),
        allow_search: opts.allow_search,
        search_limit: opts.search_limit.clamp(1, 50),
    })
}

impl BandcampSource {
    async fn fetch_html(&self, url: &str) -> Result<Option<String>, String> {
        let res = self
            .client
            .get(url)
            .header("User-Agent", USER_AGENT)
            .send()
            .await
            .map_err(|e| format!("Bandcamp page request failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(format!("Bandcamp page returned HTTP {}", res.status()));
        }
        res.text()
            .await
            .map(Some)
            .map_err(|e| format!("Bandcamp page read failed: {}", e.without_url()))
    }

    async fn search(&self, query: &str) -> Result<LoadOutcome, String> {
        let res = self
            .client
            .post(SEARCH_API)
            .header("User-Agent", USER_AGENT)
            .json(&json!({
                "search_text": query,
                "full_page": false,
                "search_filter": "t",
            }))
            .send()
            .await
            .map_err(|e| format!("Bandcamp search failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("Bandcamp search returned HTTP {}", res.status()));
        }
        let data: Value = res
            .json()
            .await
            .map_err(|e| format!("invalid Bandcamp search JSON: {}", e.without_url()))?;
        let tracks: Vec<Track> = data
            .pointer("/auto/results")
            .and_then(Value::as_array)
            .map(|items| {
                items.iter().filter_map(model::parse_search_item).take(self.search_limit).collect()
            })
            .unwrap_or_default();
        Ok(if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) })
    }

    async fn track(&self, base_url: &str, url: &str) -> Result<LoadOutcome, String> {
        let Some(html) = self.fetch_html(url).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let tralbum = model::extract_tralbum(&html)?;
        let artist = tralbum.get("artist").and_then(Value::as_str).unwrap_or(UNKNOWN_AUTHOR);
        let artwork = model::artwork_url(&tralbum);
        let isrc = tralbum
            .pointer("/current/isrc")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let Some(first) = tralbum.pointer("/trackinfo/0") else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::parse_tralbum_track(
            first,
            base_url,
            artist,
            artwork.as_deref(),
            isrc,
            None,
            None,
        )
        .map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn album(&self, base_url: &str, url: &str) -> Result<LoadOutcome, String> {
        let Some(html) = self.fetch_html(url).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let tralbum = model::extract_tralbum(&html)?;
        let artist = tralbum
            .get("artist")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(UNKNOWN_AUTHOR);
        let album_title = tralbum
            .pointer("/current/title")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or("Bandcamp Album")
            .to_owned();
        let artwork = model::artwork_url(&tralbum);
        let tracks: Vec<Track> = tralbum
            .get("trackinfo")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| {
                        model::parse_tralbum_track(
                            item,
                            base_url,
                            artist,
                            artwork.as_deref(),
                            None,
                            Some(album_title.clone()),
                            Some(url.to_owned()),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let total = u64::try_from(tracks.len()).ok();
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            "album",
            album_title,
            tracks,
            url.to_owned(),
            artwork,
            Some(artist.to_owned()),
            total,
        )))
    }

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier, self.allow_search) else {
            return LoadOutcome::Empty;
        };
        let res = match route {
            RouteKind::Search(q) => self.search(&q).await,
            RouteKind::Track { base_url, url } => self.track(&base_url, &url).await,
            RouteKind::Album { base_url, url } => self.album(&base_url, &url).await,
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

#[async_trait]
impl AudioSource for BandcampSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(identifier, self.allow_search)
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        self.resolve(identifier).await
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved Bandcamp track"))?;
        let html = self
            .fetch_html(&info.identifier)
            .await?
            .ok_or_else(|| String::from("Bandcamp track page returned 404"))?;
        let tralbum = model::extract_tralbum(&html)?;
        let url = model::extract_stream_url(&tralbum)
            .ok_or_else(|| String::from("Bandcamp track has no streamable audio file"))?;
        Ok(ctx.http_input(&url))
    }
}
