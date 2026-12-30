use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::sync::Arc;

use kairo_core::track::Track;
use kairo_sources::LoadOutcome;

use super::tracks::{TrackResponse, decode_track, encode_snapshot};
use super::{ApiJson, ApiQuery};
use crate::players::filters::Omissible;
use crate::players::{
    CrossfadeSettings, FiltersUpdate, GuildId, GuildPlayer, PlayerRuntime, TapeSettings, VoiceState,
};
use crate::server::AppState;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlayerResponse {
    guild_id: String,
    track: Option<TrackResponse>,
    next_track: Option<TrackResponse>,
    volume: u16,
    paused: bool,
    state: PlayerStateResponse,
    voice: VoiceState,
    filters: Map<String, Value>,
    crossfade: CrossfadeSettings,
}

#[derive(Debug, Serialize)]
struct PlayerStateResponse {
    time: u64,
    position: u64,
    connected: bool,
    ping: i64,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdatePlayerQuery {
    #[serde(default)]
    no_replace: bool,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlayerUpdateRequest {
    #[serde(default)]
    track: Omissible<Option<TrackUpdate>>,
    #[serde(default)]
    encoded_track: Omissible<Option<String>>,
    #[serde(default)]
    identifier: Omissible<Option<String>>,
    #[serde(default)]
    position: Option<u64>,
    #[serde(default)]
    end_time: Option<i64>,
    #[serde(default)]
    volume: Option<u16>,
    #[serde(default)]
    paused: Option<bool>,
    #[serde(default)]
    filters: Option<FiltersUpdate>,
    #[serde(default)]
    voice: Option<VoiceUpdate>,
    #[serde(default)]
    next_track: Omissible<Option<TrackUpdate>>,
    #[serde(default)]
    crossfade: Omissible<Option<CrossfadeSettings>>,
    #[serde(default)]
    tape: Omissible<Option<TapeSettings>>,
    #[serde(default)]
    transition: Omissible<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TrackUpdate {
    #[serde(default)]
    encoded: Omissible<Option<String>>,
    #[serde(default)]
    identifier: Option<String>,
    #[serde(default)]
    user_data: Option<Map<String, Value>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VoiceUpdate {
    token: Option<String>,
    endpoint: Option<String>,
    session_id: Option<String>,
    channel_id: Option<String>,
}

pub(crate) async fn list_players(
    State(state): State<AppState>,
    Path(session_id): Path<String>,
) -> Response {
    let Some(players) = state.sessions.list_players(&session_id) else {
        return (StatusCode::NOT_FOUND, "Session not found").into_response();
    };
    let mut out = Vec::with_capacity(players.len());
    for player in players {
        match render_player(&player).await {
            Ok(res) => out.push(res),
            Err(status) => return status.into_response(),
        }
    }
    Json(out).into_response()
}

pub(crate) async fn get_player(
    State(state): State<AppState>,
    Path((session_id, guild_id)): Path<(String, String)>,
) -> Response {
    let Some(guild_id) = GuildId::parse(&guild_id) else {
        return (StatusCode::BAD_REQUEST, "Invalid guildId").into_response();
    };
    let Some(player) = state.sessions.get_player(&session_id, guild_id) else {
        return (StatusCode::NOT_FOUND, "Player not found").into_response();
    };
    render_player_response(&player).await
}

pub(crate) async fn destroy_player(
    State(state): State<AppState>,
    Path((session_id, guild_id)): Path<(String, String)>,
) -> Response {
    let Some(guild_id) = GuildId::parse(&guild_id) else {
        return (StatusCode::BAD_REQUEST, "Invalid guildId").into_response();
    };
    if state.sessions.user_id(&session_id).is_none() {
        return (StatusCode::NOT_FOUND, "Session not found").into_response();
    }
    if let Some(player) = state.sessions.remove_player(&session_id, guild_id) {
        player.shutdown().await;
    }
    StatusCode::NO_CONTENT.into_response()
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlayerLyricsQuery {
    #[serde(default)]
    skip_track_source: bool,
}

pub(crate) async fn get_player_lyrics(
    State(state): State<AppState>,
    Path((session_id, guild_id)): Path<(String, String)>,
    ApiQuery(query): ApiQuery<PlayerLyricsQuery>,
) -> Response {
    let Some(guild_id) = GuildId::parse(&guild_id) else {
        return (StatusCode::BAD_REQUEST, "Invalid guildId").into_response();
    };
    if state.sessions.user_id(&session_id).is_none() {
        return (StatusCode::NOT_FOUND, "Session not found").into_response();
    }
    let Some(player) = state.sessions.get_player(&session_id, guild_id) else {
        return (StatusCode::NOT_FOUND, "Player not found").into_response();
    };
    let Some(track) = player.active_track() else {
        return (StatusCode::NOT_FOUND, "No track playing").into_response();
    };
    super::routes::lyrics_response(&state, &track, query.skip_track_source).await
}

pub(crate) async fn update_player(
    State(state): State<AppState>,
    Path((session_id, guild_id_raw)): Path<(String, String)>,
    ApiQuery(query): ApiQuery<UpdatePlayerQuery>,
    ApiJson(body): ApiJson<PlayerUpdateRequest>,
) -> Response {
    let Some(guild_id) = GuildId::parse(&guild_id_raw) else {
        return (StatusCode::BAD_REQUEST, "Invalid guildId").into_response();
    };
    let Some(user_id) = state.sessions.user_id(&session_id) else {
        return (StatusCode::NOT_FOUND, "Session not found").into_response();
    };

    if let Some(end_time) = body.end_time
        && end_time <= 0
    {
        return (StatusCode::BAD_REQUEST, "End time must be greater than 0").into_response();
    }
    if let Some(volume) = body.volume
        && volume > 1000
    {
        return (StatusCode::BAD_REQUEST, "Volume must be between 0 and 1000").into_response();
    }

    let parsed_filters = if let Some(filters) = body.filters {
        let disabled = filters.disabled_by(state.filter_policy);
        if !disabled.is_empty() {
            let msg = format!("Filters disabled by configuration: {}", disabled.join(", "));
            tracing::warn!(guild = %guild_id, %msg, "player update rejected");
            return (StatusCode::BAD_REQUEST, msg).into_response();
        }
        match filters.into_parts() {
            Ok((filters, wire)) => {
                if let Some(map) = wire.get("pluginFilters").and_then(Value::as_object) {
                    for name in map.keys() {
                        if matches!(
                            name.as_str(),
                            "high-pass" | "low-pass" | "normalization" | "echo"
                        ) {
                            continue;
                        }
                        if state.plugins.has_plugin_filter(name).is_none() {
                            let msg = format!("Unknown plugin filter: {name}");
                            tracing::warn!(guild = %guild_id, %msg, "player update rejected");
                            return (StatusCode::BAD_REQUEST, msg).into_response();
                        }
                    }
                }
                Some((filters, wire))
            }
            Err(msg) => {
                tracing::warn!(guild = %guild_id, %msg, "player update invalid filters");
                return (StatusCode::BAD_REQUEST, msg).into_response();
            }
        }
    } else {
        None
    };

    let voice_target = match body.voice {
        Some(v) => match parse_voice_update(v) {
            Ok(parsed) => Some(parsed),
            Err(msg) => {
                tracing::warn!(guild = %guild_id, %msg, "player update invalid voice");
                return (StatusCode::BAD_REQUEST, msg).into_response();
            }
        },
        None => None,
    };

    let runtime = PlayerRuntime {
        sources: state.sources.clone(),
        codecs: state.codecs.clone(),
        sessions: state.sessions.clone(),
        audio_bus: state.audio_bus.clone(),
        metrics: state.metrics.clone(),
        scheduler: state.scheduler.clone(),
        session_id: session_id.clone(),
        bitrate: state.opus_bitrate,
        connect_timeout: state.voice_connect_timeout,
        default_crossfade: state.default_crossfade,
        frame_buffer_duration: state.frame_buffer_duration,
        start: state.start,
        stuck_threshold: state.stuck_threshold,
        plugins: Arc::downgrade(&state.plugins),
    };
    let Some(player) = state.sessions.get_or_create_player(&session_id, guild_id, runtime) else {
        return (StatusCode::NOT_FOUND, "Session not found").into_response();
    };

    if let Some((channel_id, voice_state)) = voice_target {
        match player.connect_voice(channel_id, user_id, voice_state).await {
            Ok(true) => player.emit_update().await,
            Ok(false) => {}
            Err(err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("Failed to connect to voice server: {err}"),
                )
                    .into_response();
            }
        }
    }

    if let Some((filters, wire)) = parsed_filters
        && let Err(msg) = player.set_filters(filters, wire)
    {
        return (StatusCode::BAD_REQUEST, msg).into_response();
    }

    if let Some(volume) = body.volume {
        player.set_volume(volume);
    }

    match body.crossfade {
        Omissible::Omitted => {}
        Omissible::Present(None) => player.set_crossfade(None),
        Omissible::Present(Some(cfg)) => player.set_crossfade(Some(cfg.to_engine())),
    }

    match body.tape {
        Omissible::Omitted => {}
        Omissible::Present(None) => player.set_tape(None),
        Omissible::Present(Some(cfg)) => player.set_tape(cfg.to_engine()),
    }

    let next_track_action = match body.next_track {
        Omissible::Omitted => None,
        Omissible::Present(None) => Some(TrackAction::Stop),
        Omissible::Present(Some(t)) => Some(
            resolve_track_action(
                &state,
                Omissible::Present(Some(t)),
                Omissible::Omitted,
                Omissible::Omitted,
            )
            .await,
        ),
    };

    let track_action =
        resolve_track_action(&state, body.track, body.encoded_track, body.identifier).await;
    match track_action {
        TrackAction::Unchanged => {
            let mut changed = false;
            if let Some(paused) = body.paused {
                player.set_paused(paused);
                changed = true;
            }
            if let Some(pos) = body.position {
                if let Err(msg) = player.seek(pos).await {
                    return (StatusCode::BAD_REQUEST, msg).into_response();
                }
                changed = true;
            }
            if let Some(end_time) = body.end_time {
                player.set_end_time(u64::try_from(end_time).ok());
            }
            if changed {
                player.emit_update().await;
            }
        }
        TrackAction::Stop => {
            if let Some(paused) = body.paused {
                player.set_paused(paused);
            }
            player.stop().await;
        }
        TrackAction::Play(track) => {
            if !(query.no_replace && player.has_active_track()) {
                let pause = body.paused.unwrap_or(false);
                let end_ms = body.end_time.and_then(|v| u64::try_from(v).ok());
                if let Err(err) = player.play(track, body.position, end_ms, pause).await {
                    tracing::warn!(guild = %guild_id, %err, "player update play failed");
                    return (StatusCode::BAD_REQUEST, err).into_response();
                }
            }
        }
        TrackAction::Error(status, msg) => {
            tracing::warn!(guild = %guild_id, %status, %msg, "player update track resolution failed");
            return (status, msg).into_response();
        }
    }

    match next_track_action {
        None => {}
        Some(TrackAction::Stop | TrackAction::Unchanged) => player.set_next_track(None),
        Some(TrackAction::Play(next)) => player.set_next_track(Some(next)),
        Some(TrackAction::Error(status, msg)) => {
            tracing::warn!(guild = %guild_id, %status, %msg, "player update nextTrack resolution failed");
            return (status, msg).into_response();
        }
    }

    if body.transition.into_option() == Some(true)
        && let Err(msg) = player.transition_now().await
    {
        return (StatusCode::BAD_REQUEST, msg).into_response();
    }

    render_player_response(&player).await
}

enum TrackAction {
    Unchanged,
    Stop,
    Play(Track),
    Error(StatusCode, String),
}

async fn resolve_track_action(
    state: &AppState,
    track: Omissible<Option<TrackUpdate>>,
    encoded_track: Omissible<Option<String>>,
    identifier: Omissible<Option<String>>,
) -> TrackAction {
    match track {
        Omissible::Present(None) => return TrackAction::Stop,
        Omissible::Present(Some(t)) => {
            let user_data = t.user_data;
            let encoded = t.encoded.into_option().flatten();
            let ident = t.identifier;
            if encoded.is_none() && ident.is_none() {
                return TrackAction::Stop;
            }
            return load_or_decode_track(state, encoded, ident, user_data).await;
        }
        Omissible::Omitted => {}
    }

    let enc = encoded_track.into_option();
    let id = identifier.into_option();
    if let Some(None) = enc
        && id.is_none()
    {
        return TrackAction::Stop;
    }
    if enc.is_none() && id.is_none() {
        return TrackAction::Unchanged;
    }
    load_or_decode_track(state, enc.flatten(), id.flatten(), None).await
}

async fn load_or_decode_track(
    state: &AppState,
    encoded: Option<String>,
    identifier: Option<String>,
    user_data: Option<Map<String, Value>>,
) -> TrackAction {
    let mut track = if let Some(encoded) = encoded {
        match decode_track(&encoded, &state.codecs) {
            Ok(t) => t,
            Err(_) => {
                return TrackAction::Error(
                    StatusCode::BAD_REQUEST,
                    String::from("Invalid encoded track"),
                );
            }
        }
    } else if let Some(ident) = identifier {
        match state.sources.load(&ident).await {
            LoadOutcome::Track(mut t) => {
                state.plugins.modify_track_plugin_info(&mut t);
                t
            }
            LoadOutcome::Search(mut list) if !list.is_empty() => {
                let mut t = list.remove(0);
                state.plugins.modify_track_plugin_info(&mut t);
                t
            }
            LoadOutcome::Playlist(p) if !p.tracks().is_empty() => {
                let mut t = p.tracks()[0].make_clone();
                state.plugins.modify_track_plugin_info(&mut t);
                t
            }
            LoadOutcome::Search(_) | LoadOutcome::Playlist(_) | LoadOutcome::Empty => {
                return TrackAction::Error(StatusCode::BAD_REQUEST, String::from("No track found"));
            }
            LoadOutcome::Error { message, .. } => {
                return TrackAction::Error(StatusCode::BAD_REQUEST, message);
            }
        }
    } else {
        return TrackAction::Stop;
    };

    if let Some(data) = user_data {
        track.set_user_data(data);
    }
    TrackAction::Play(track)
}

fn required_str(value: Option<String>, field: &str) -> Result<String, String> {
    value.filter(|s| !s.is_empty()).ok_or_else(|| format!("{field} is required"))
}

fn parse_voice_update(v: VoiceUpdate) -> Result<(u64, VoiceState), String> {
    let token = required_str(v.token, "voice.token")?;
    let endpoint = required_str(v.endpoint, "voice.endpoint")?;
    let session_id = required_str(v.session_id, "voice.sessionId")?;
    let channel_raw = v.channel_id.filter(|s| !s.is_empty());
    let channel_id = match channel_raw.as_deref() {
        Some(raw) => raw.parse::<u64>().map_err(|_| String::from("Invalid voice.channelId"))?,
        None => 1,
    };
    Ok((channel_id, VoiceState { token, endpoint, session_id, channel_id: channel_raw }))
}

async fn render_player_response(player: &GuildPlayer) -> Response {
    match render_player(player).await {
        Ok(res) => Json(res).into_response(),
        Err(status) => status.into_response(),
    }
}

async fn render_player(player: &GuildPlayer) -> Result<PlayerResponse, StatusCode> {
    let snap = player.snapshot().await;
    let encode_opt = |t: Option<&kairo_core::track::TrackSnapshot>| match t {
        Some(s) => encode_snapshot(s, player.codecs())
            .map(Some)
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR),
        None => Ok(None),
    };
    let track = encode_opt(snap.track.as_ref())?;
    let next_track = encode_opt(snap.next_track.as_ref())?;
    Ok(PlayerResponse {
        guild_id: player.guild_id().to_string(),
        track,
        next_track,
        volume: snap.volume,
        paused: snap.paused,
        state: PlayerStateResponse {
            time: crate::utils::now_millis(),
            position: snap.position,
            connected: snap.connected,
            ping: snap.ping,
        },
        voice: snap.voice,
        filters: snap.filters,
        crossfade: snap.crossfade,
    })
}
