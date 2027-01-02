use std::net::IpAddr;
use std::str::FromStr;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use kairo_core::track::codec::TrackCodecs;
use kairo_core::track::{Playlist, Track};
use kairo_sources::{LoadOutcome, SearchTypes};

use super::tracks::{TrackResponse, decode_track, encode_track, to_response as track_to_response};
use super::{ApiJson, ApiQuery};
use crate::server::AppState;
use crate::telemetry::stats;

const VERSION: &str = env!("CARGO_PKG_VERSION");

pub(crate) async fn version() -> &'static str {
    VERSION
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct VersionInfo {
    semver: String,
    major: u32,
    minor: u32,
    patch: u32,
    pre_release: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct GitInfo {
    branch: String,
    commit: String,
    commit_time: i64,
}

#[derive(Serialize)]
struct PluginMeta {
    name: String,
    version: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InfoResponse {
    version: VersionInfo,
    build_time: i64,
    git: GitInfo,
    jvm: String,
    lavaplayer: String,
    source_managers: Vec<String>,
    filters: Vec<String>,
    plugins: Vec<PluginMeta>,
}

pub(crate) async fn info(State(state): State<AppState>) -> Json<InfoResponse> {
    let (core, pre) = VERSION.split_once('-').unwrap_or((VERSION, ""));
    let mut parts = core.split('.');
    let num = |p: Option<&str>| p.and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
    let epoch = |k: Option<&'static str>| k.and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    Json(InfoResponse {
        version: VersionInfo {
            semver: VERSION.to_owned(),
            major: num(parts.next()),
            minor: num(parts.next()),
            patch: num(parts.next()),
            pre_release: (!pre.is_empty()).then(|| pre.to_owned()),
        },
        build_time: epoch(option_env!("KAIRO_BUILD_TIME_UNIX_MS")),
        git: GitInfo {
            branch: option_env!("KAIRO_GIT_BRANCH").unwrap_or_default().to_owned(),
            commit: option_env!("KAIRO_GIT_COMMIT").unwrap_or_default().to_owned(),
            commit_time: epoch(option_env!("KAIRO_GIT_COMMIT_TIME_UNIX_MS")),
        },
        jvm: String::from("n/a"),
        lavaplayer: String::from("n/a"),
        source_managers: state.sources.source_names(),
        filters: state.filter_policy.enabled_names().map(str::to_owned).collect(),
        plugins: state
            .plugins
            .versions
            .iter()
            .map(|(name, version)| PluginMeta { name: name.clone(), version: version.clone() })
            .collect(),
    })
}

pub(crate) async fn get_stats(State(state): State<AppState>) -> Json<stats::StatsPayload> {
    Json(stats::collect_stats(&state, false))
}

pub(crate) async fn metrics(State(state): State<AppState>) -> Response {
    if state.metrics_endpoint.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    (
        StatusCode::OK,
        [(axum::http::header::CONTENT_TYPE, "text/plain; version=0.0.4; charset=utf-8")],
        stats::render_prometheus(&state).await,
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub(crate) struct LoadQuery {
    identifier: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LoadResponse {
    load_type: &'static str,
    data: Option<LoadData>,
}

#[derive(Serialize)]
#[serde(untagged)]
pub(crate) enum LoadData {
    Track(TrackResponse),
    Playlist(PlaylistResponse),
    Search(Vec<TrackResponse>),
    Error(ExceptionResponse),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlaylistResponse {
    info: PlaylistInfo,
    plugin_info: Map<String, Value>,
    tracks: Vec<TrackResponse>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlaylistInfo {
    name: String,
    selected_track: i32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ExceptionResponse {
    message: Option<String>,
    severity: &'static str,
    cause: String,
    cause_stack_trace: String,
}

pub(crate) async fn loadtracks(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<LoadQuery>,
) -> Json<LoadResponse> {
    let guessed_source = state.sources.source_for_identifier(&query.identifier).unwrap_or("none");
    let outcome = state.sources.load(&query.identifier).await;
    let res = match outcome {
        LoadOutcome::Track(track) => {
            let source = track.info().map_or("unknown", |i| i.source_name.as_str()).to_owned();
            match encode_track(&track, &state.codecs) {
                Ok(t) => {
                    state.metrics.record_load(&source, "track");
                    LoadResponse { load_type: "track", data: Some(LoadData::Track(t)) }
                }
                Err(err) => {
                    state.metrics.record_load(&source, "error");
                    LoadResponse {
                        load_type: "error",
                        data: Some(LoadData::Error(ExceptionResponse {
                            message: Some(err.to_string()),
                            severity: "fault",
                            cause: err.to_string(),
                            cause_stack_trace: String::new(),
                        })),
                    }
                }
            }
        }
        LoadOutcome::Playlist(playlist) => {
            let source = first_source(playlist.tracks());
            state.metrics.record_load(&source, "playlist");
            let tracks = encode_all(playlist.tracks(), &state.codecs);
            let selected_track =
                playlist.selected_track_index().and_then(|i| i32::try_from(i).ok()).unwrap_or(-1);
            LoadResponse {
                load_type: "playlist",
                data: Some(LoadData::Playlist(PlaylistResponse {
                    info: PlaylistInfo { name: playlist.name().to_owned(), selected_track },
                    plugin_info: Map::new(),
                    tracks,
                })),
            }
        }
        LoadOutcome::Search(list) => {
            let source = first_source(&list);
            let tracks = encode_all(&list, &state.codecs);
            if tracks.is_empty() {
                state.metrics.record_load(&source, "empty");
                LoadResponse { load_type: "empty", data: None }
            } else {
                state.metrics.record_load(&source, "search");
                LoadResponse { load_type: "search", data: Some(LoadData::Search(tracks)) }
            }
        }
        LoadOutcome::Empty => {
            state.metrics.record_load(guessed_source, "empty");
            LoadResponse { load_type: "empty", data: None }
        }
        LoadOutcome::Error { message, severity, cause } => {
            state.metrics.record_load(guessed_source, "error");
            LoadResponse {
                load_type: "error",
                data: Some(LoadData::Error(ExceptionResponse {
                    message: Some(message),
                    severity: match severity {
                        kairo_core::ExceptionSeverity::Common => "common",
                        kairo_core::ExceptionSeverity::Suspicious => "suspicious",
                        kairo_core::ExceptionSeverity::Fault => "fault",
                    },
                    cause,
                    cause_stack_trace: String::new(),
                })),
            }
        }
    };
    Json(res)
}

#[derive(Debug, Deserialize)]
pub(crate) struct LoadSearchQuery {
    query: String,
    #[serde(default)]
    types: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct SearchTextResponse {
    text: String,
    plugin: Map<String, Value>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SearchResponse {
    tracks: Vec<TrackResponse>,
    albums: Vec<PlaylistResponse>,
    artists: Vec<PlaylistResponse>,
    playlists: Vec<PlaylistResponse>,
    texts: Vec<SearchTextResponse>,
    plugin: Map<String, Value>,
}

pub(crate) async fn loadsearch(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<LoadSearchQuery>,
) -> Response {
    let types = SearchTypes::from_csv(query.types.as_deref());
    match state.sources.load_search(&query.query, types).await {
        Ok(Some(res)) => {
            let tracks = encode_all(&res.tracks, &state.codecs);
            let albums: Vec<PlaylistResponse> =
                res.albums.iter().map(playlist_stub_response).collect();
            let artists: Vec<PlaylistResponse> =
                res.artists.iter().map(playlist_stub_response).collect();
            let playlists: Vec<PlaylistResponse> =
                res.playlists.iter().map(playlist_stub_response).collect();
            let texts: Vec<SearchTextResponse> = res
                .texts
                .into_iter()
                .map(|t| SearchTextResponse { text: t.text, plugin: t.plugin })
                .collect();
            if tracks.is_empty()
                && albums.is_empty()
                && artists.is_empty()
                && playlists.is_empty()
                && texts.is_empty()
            {
                return StatusCode::NO_CONTENT.into_response();
            }
            Json(SearchResponse { tracks, albums, artists, playlists, texts, plugin: res.plugin })
                .into_response()
        }
        Ok(None) => StatusCode::NO_CONTENT.into_response(),
        Err(err) => (StatusCode::INTERNAL_SERVER_ERROR, err).into_response(),
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DecodeQuery {
    #[serde(default)]
    encoded_track: Option<String>,
    #[serde(default)]
    track: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LyricsQuery {
    track: String,
    #[serde(default)]
    skip_track_source: bool,
}

pub(crate) async fn load_lyrics(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<LyricsQuery>,
) -> Response {
    let Ok(track) = decode_track(&query.track, &state.codecs) else {
        return decode_failed();
    };
    lyrics_response(&state, &track, query.skip_track_source).await
}

pub(crate) async fn lyrics_response(
    state: &AppState,
    track: &Track,
    skip_track_source: bool,
) -> Response {
    match state.sources.load_lyrics(track, skip_track_source).await {
        Some(lyrics) => Json(lyrics).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    }
}

pub(crate) async fn decodetrack(
    State(state): State<AppState>,
    ApiQuery(query): ApiQuery<DecodeQuery>,
) -> Response {
    let Some(encoded) = query.encoded_track.or(query.track) else {
        return (StatusCode::BAD_REQUEST, "No track to decode provided").into_response();
    };
    match decode_response(&encoded, &state.codecs) {
        Some(res) => Json(res).into_response(),
        None => decode_failed(),
    }
}

pub(crate) async fn decodetracks(
    State(state): State<AppState>,
    ApiJson(encoded_tracks): ApiJson<Vec<String>>,
) -> Response {
    if encoded_tracks.is_empty() {
        return (StatusCode::BAD_REQUEST, "No tracks to decode provided").into_response();
    }
    let mut out = Vec::with_capacity(encoded_tracks.len());
    for encoded in &encoded_tracks {
        let Some(res) = decode_response(encoded, &state.codecs) else {
            return decode_failed();
        };
        out.push(res);
    }
    Json(out).into_response()
}

#[derive(Debug, Deserialize)]
pub(crate) struct SessionPatch {
    #[serde(default)]
    resuming: Option<bool>,
    #[serde(default)]
    timeout: Option<i64>,
}

#[derive(Serialize)]
struct SessionPatchResponse {
    resuming: bool,
    timeout: i64,
}

pub(crate) async fn update_session(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
    ApiJson(body): ApiJson<SessionPatch>,
) -> Response {
    match state.sessions.set_resume(&session_id, body.resuming, body.timeout) {
        Some((resuming, timeout)) => {
            Json(SessionPatchResponse { resuming, timeout }).into_response()
        }
        None => (StatusCode::NOT_FOUND, "Session not found").into_response(),
    }
}

pub(crate) async fn routeplanner_status(State(state): State<AppState>) -> Response {
    match &state.route_planner {
        Some(planner) => Json(planner.status()).into_response(),
        None => StatusCode::NO_CONTENT.into_response(),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct FreeAddressBody {
    address: String,
}

pub(crate) async fn routeplanner_free_address(
    State(state): State<AppState>,
    ApiJson(body): ApiJson<FreeAddressBody>,
) -> Response {
    let Some(planner) = &state.route_planner else {
        return routeplanner_disabled();
    };
    let Ok(addr) = IpAddr::from_str(body.address.trim()) else {
        return (StatusCode::BAD_REQUEST, format!("Invalid address: {}", body.address))
            .into_response();
    };
    planner.free_address(addr);
    StatusCode::NO_CONTENT.into_response()
}

pub(crate) async fn routeplanner_free_all(State(state): State<AppState>) -> Response {
    let Some(planner) = &state.route_planner else {
        return routeplanner_disabled();
    };
    planner.free_all();
    StatusCode::NO_CONTENT.into_response()
}

fn first_source(tracks: &[Track]) -> String {
    tracks.first().and_then(|t| t.info()).map_or("unknown", |i| i.source_name.as_str()).to_owned()
}

fn encode_all(tracks: &[Track], codecs: &TrackCodecs) -> Vec<TrackResponse> {
    tracks.iter().filter_map(|t| encode_track(t, codecs).ok()).collect()
}

fn playlist_stub_response(playlist: &Playlist) -> PlaylistResponse {
    PlaylistResponse {
        info: PlaylistInfo { name: playlist.name().to_owned(), selected_track: -1 },
        plugin_info: playlist.plugin_info().clone(),
        tracks: Vec::new(),
    }
}

fn decode_response(encoded: &str, codecs: &TrackCodecs) -> Option<TrackResponse> {
    let track = decode_track(encoded, codecs).ok()?;
    let snap = track.snapshot(track.initial_position());
    track_to_response(encoded, &snap).ok()
}

fn decode_failed() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, "Failed to decode track").into_response()
}

fn routeplanner_disabled() -> Response {
    (StatusCode::INTERNAL_SERVER_ERROR, "Can't access disabled route planner").into_response()
}
