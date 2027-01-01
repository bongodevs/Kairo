use async_trait::async_trait;
use kairo_core::ExceptionSeverity;
use kairo_core::track::Track;
use serde::Deserialize;
use serde_json::{Value, json};
use songbird::input::Input;

use super::model::{self, SOURCE};
use super::router::{self, RouteKind};
use crate::common::{encode_uri_component, load_error, parse_tracks, playlist_with_meta};
use crate::config::SourcesConfig;
use crate::source::{AudioSource, LoadOutcome, SourceContext};

const REST_API: &str = "https://api.mixcloud.com";
const GRAPHQL_API: &str = "https://app.mixcloud.com/graphql";

#[derive(Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct MixcloudOptions {
    search_limit: usize,
}

impl Default for MixcloudOptions {
    fn default() -> Self {
        Self { search_limit: 10 }
    }
}

pub struct MixcloudSource {
    client: crate::outbound::MediaClient,
    search_limit: usize,
    playlist_load_limit: usize,
}

pub(crate) fn build(cfg: &SourcesConfig, ctx: &SourceContext) -> Option<MixcloudSource> {
    let (common, opts) = cfg.provider::<MixcloudOptions>(SOURCE)?;
    tracing::info!("mixcloud source ready");
    Some(MixcloudSource {
        client: ctx.http().clone(),
        search_limit: opts.search_limit.clamp(1, 50),
        playlist_load_limit: common.playlist_load_limit.max(1),
    })
}

impl MixcloudSource {
    async fn rest_get(&self, path: &str) -> Result<Option<Value>, String> {
        let res = self
            .client
            .get(format!("{REST_API}{path}"))
            .header("Accept", "application/json")
            .send()
            .await
            .map_err(|e| format!("Mixcloud REST failed: {e}"))?;
        if res.status().as_u16() == 404 {
            return Ok(None);
        }
        if !res.status().is_success() {
            return Err(format!("Mixcloud REST returned HTTP {}", res.status()));
        }
        res.json::<Value>()
            .await
            .map(Some)
            .map_err(|e| format!("invalid Mixcloud JSON: {}", e.without_url()))
    }

    async fn graphql_cloudcast(&self, username: &str, slug: &str) -> Result<Option<Value>, String> {
        let query = r#"query Cloudcast($username: String!, $slug: String!) {
            cloudcastLookup(lookup: { username: $username, slug: $slug }) {
                name
                slug
                audioLength
                owner { displayName username }
                picture { url }
                streamInfo { hlsUrl url }
            }
        }"#;
        let res = self
            .client
            .post(GRAPHQL_API)
            .header("Accept", "application/json")
            .json(&json!({
                "query": query,
                "variables": { "username": username, "slug": slug },
            }))
            .send()
            .await
            .map_err(|e| format!("Mixcloud GraphQL failed: {e}"))?;
        if !res.status().is_success() {
            return Err(format!("Mixcloud GraphQL returned HTTP {}", res.status()));
        }
        let body: Value = res
            .json()
            .await
            .map_err(|e| format!("invalid Mixcloud GraphQL JSON: {}", e.without_url()))?;
        Ok(body.pointer("/data/cloudcastLookup").filter(|v| !v.is_null()).cloned())
    }

    async fn search(&self, query: &str) -> Result<LoadOutcome, String> {
        let path = format!(
            "/search/?q={}&type=cloudcast&limit={}",
            encode_uri_component(query),
            self.search_limit
        );
        let Some(data) = self.rest_get(&path).await? else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks = parse_tracks(data.get("data"), model::parse_rest_track);
        Ok(if tracks.is_empty() { LoadOutcome::Empty } else { LoadOutcome::Search(tracks) })
    }

    async fn track(&self, username: &str, slug: &str) -> Result<LoadOutcome, String> {
        if let Some(node) = self.graphql_cloudcast(username, slug).await?
            && let Some(track) = model::parse_graphql_track(username, slug, &node)
        {
            return Ok(LoadOutcome::Track(track));
        }
        let Some(rest) = self.rest_get(&format!("/{username}/{slug}/")).await? else {
            return Ok(LoadOutcome::Empty);
        };
        Ok(model::parse_rest_track(&rest).map_or(LoadOutcome::Empty, LoadOutcome::Track))
    }

    async fn user_or_playlist(
        &self,
        username: &str,
        playlist_slug: Option<&str>,
    ) -> Result<LoadOutcome, String> {
        let limit = self.playlist_load_limit.saturating_mul(20).min(100);
        let base_path = match playlist_slug {
            Some(slug) => format!("/{username}/playlists/{slug}"),
            None => format!("/{username}"),
        };
        let Some(list) = self.rest_get(&format!("{base_path}/cloudcasts/?limit={limit}")).await?
        else {
            return Ok(LoadOutcome::Empty);
        };
        let tracks = parse_tracks(list.get("data"), model::parse_rest_track);
        if tracks.is_empty() {
            return Ok(LoadOutcome::Empty);
        }
        let meta = self.rest_get(&format!("{base_path}/")).await.ok().flatten();
        let name = meta
            .as_ref()
            .and_then(|m| m.get("name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .unwrap_or_else(|| {
                playlist_slug.map_or_else(|| format!("{username}'s Mixes"), str::to_owned)
            });
        let artwork = meta.as_ref().and_then(|m| model::best_picture(m.get("pictures")));
        let total = u64::try_from(tracks.len()).ok();
        let kind = if playlist_slug.is_some() { "playlist" } else { "artist" };
        Ok(LoadOutcome::Playlist(playlist_with_meta(
            kind,
            name,
            tracks,
            format!("https://www.mixcloud.com{base_path}/"),
            artwork,
            Some(username.to_owned()),
            total,
        )))
    }

    async fn resolve(&self, identifier: &str) -> LoadOutcome {
        let Some(route) = router::route(identifier) else {
            return LoadOutcome::Empty;
        };
        let res = match route {
            RouteKind::Search(q) => self.search(&q).await,
            RouteKind::Track { username, slug } => self.track(&username, &slug).await,
            RouteKind::Playlist { username, slug } => {
                self.user_or_playlist(&username, Some(&slug)).await
            }
            RouteKind::User(username) => self.user_or_playlist(&username, None).await,
        };
        res.unwrap_or_else(|msg| load_error(msg, ExceptionSeverity::Suspicious))
    }
}

#[async_trait]
impl AudioSource for MixcloudSource {
    fn name(&self) -> &'static str {
        SOURCE
    }

    fn can_handle(&self, identifier: &str) -> bool {
        router::matches(identifier)
    }

    async fn load(&self, identifier: &str, _ctx: &SourceContext) -> LoadOutcome {
        self.resolve(identifier).await
    }

    async fn open(&self, track: &Track, ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("unresolved Mixcloud track"))?;
        let (username, slug) = info
            .identifier
            .split_once('/')
            .ok_or_else(|| String::from("invalid Mixcloud track identifier"))?;
        let node = self
            .graphql_cloudcast(username, slug)
            .await?
            .ok_or_else(|| String::from("Mixcloud track not found"))?;
        let stream = node
            .get("streamInfo")
            .ok_or_else(|| String::from("Mixcloud track missing streamInfo"))?;
        if let Some(enc) = stream.get("hlsUrl").and_then(Value::as_str).filter(|s| !s.is_empty()) {
            let url = model::decrypt_stream_url(enc)?;
            return Ok(ctx.vod_hls_input(&url));
        }
        let enc = stream
            .get("url")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| String::from("Mixcloud track has no playable stream URL"))?;
        let url = model::decrypt_stream_url(enc)?;
        Ok(ctx.http_input(&url))
    }
}
