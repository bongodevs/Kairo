//! Host-side capabilities exposed to plugins through `Host::call`.
//!
//! Plugins can inspect and drive real Kairo state (players, sessions, media streams,
//! server statistics) without any JVM-style reflection. Every call resolves the actual
//! session/player/stream owned by the server.

use std::future::Future;
use std::time::Duration;

use kairo_core::track::Track;
use kairo_core::track::codec::{DecodeTrack, TrackCodecs, decode};
use kairo_sources::LoadOutcome;
use serde_json::{Map, Value, json};
use songbird::driver::{Bitrate, Scheduler};

use super::{
    HostDispatch, HostRuntime, HostServices, PluginManager, StreamDescriptor, media_stream,
};
use crate::config::PluginConfig;
use crate::players::settings::{PlayerRuntime, PlayerSnapshot};
use crate::players::{GuildId, GuildPlayer};
use crate::rest::tracks::encode_snapshot;

impl HostDispatch for PluginManager {
    fn host_call(
        &self,
        plugin: &str,
        _runtime: HostRuntime,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        dispatch(self, plugin, method, params)
    }
}

pub(crate) fn dispatch(
    manager: &PluginManager,
    plugin: &str,
    method: &str,
    params: Value,
) -> Result<Value, String> {
    let services =
        manager.services().ok_or_else(|| String::from("plugin host services are not ready"))?;
    match method {
        "player.get" | "player.list" | "player.create" | "player.update" | "player.play"
        | "player.stop" | "player.seek" | "player.setPaused" | "player.setVolume"
        | "player.destroy" => player_call(manager, &services, method, &params),
        "session.get" | "session.list" => session_call(&services, method, &params),
        "media.stream.create"
        | "media.stream.delete"
        | "media.stream.list"
        | "media.stream.get" => stream_call(&services, method, &params),
        "server.info" => Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "plugins": manager.info().into_iter().map(|info| json!({
                "name": info.name,
                "version": info.version,
                "apiVersion": info.api_version,
                "capabilities": info.capabilities,
            })).collect::<Vec<_>>(),
        })),
        "server.stats" => {
            let (sessions, paused) = services.sessions.session_counts();
            let (players, playing) = services.sessions.player_totals();
            Ok(json!({
                "plugin": plugin,
                "sessions": sessions,
                "pausedSessions": paused,
                "players": players,
                "playingPlayers": playing,
                "streams": services.streams.active_count(),
            }))
        }
        other => Err(format!("unknown host method {other}")),
    }
}

fn session_call(services: &HostServices, method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "session.list" => {
            let ids = services.sessions.open_session_ids();
            let sessions: Vec<Value> = ids
                .into_iter()
                .map(|id| {
                    let players =
                        services.sessions.list_players(&id).map_or(0, |players| players.len());
                    json!({
                        "id": id,
                        "userId": services.sessions.user_id(&id).map(|u| u.to_string()),
                        "players": players,
                    })
                })
                .collect();
            Ok(json!({ "sessions": sessions }))
        }
        "session.get" => {
            let session_id = require_str(params, "sessionId")?;
            let Some(user_id) = services.sessions.user_id(session_id) else {
                return Err(format!("session {session_id} not found"));
            };
            let players: Vec<Value> = services
                .sessions
                .list_players(session_id)
                .unwrap_or_default()
                .iter()
                .map(|player| {
                    json!({
                        "guildId": player.guild_id().get().to_string(),
                        "playing": player.is_playing(),
                    })
                })
                .collect();
            Ok(json!({
                "id": session_id,
                "userId": user_id.to_string(),
                "players": players,
            }))
        }
        _ => Err(format!("unhandled session method {method}")),
    }
}

async fn stream_create(
    services: &HostServices,
    params: &Value,
) -> Result<StreamDescriptor, media_stream::StreamError> {
    let encoded = params.get("encodedTrack").and_then(Value::as_str);
    let identifier = params.get("identifier").and_then(Value::as_str);
    let public_base = params.get("publicBase").and_then(Value::as_str);
    services.streams.create_from_request(encoded, identifier, public_base).await
}

fn stream_call(services: &HostServices, method: &str, params: &Value) -> Result<Value, String> {
    match method {
        "media.stream.create" => {
            let created = block_on(&services.handle, stream_create(services, params))
                .map_err(|err| err.message)?;
            Ok(created.to_json())
        }
        "media.stream.delete" => {
            let id = require_str(params, "id")?;
            Ok(json!({ "deleted": services.streams.delete(id) }))
        }
        "media.stream.get" => {
            let id = require_str(params, "id")?;
            let base = params.get("publicBase").and_then(Value::as_str);
            services
                .streams
                .get_descriptor(id, base)
                .map(|descriptor| descriptor.to_json())
                .ok_or_else(|| format!("stream {id} not found"))
        }
        "media.stream.list" => {
            let base = params.get("publicBase").and_then(Value::as_str);
            Ok(json!({ "streams": services.streams.list_json(base) }))
        }
        _ => Err(format!("unhandled media stream method {method}")),
    }
}

fn player_call(
    manager: &PluginManager,
    services: &HostServices,
    method: &str,
    params: &Value,
) -> Result<Value, String> {
    let session_id = require_str(params, "sessionId")?;
    if method == "player.list" {
        let players = services
            .sessions
            .list_players(session_id)
            .ok_or_else(|| format!("session {session_id} not found"))?;
        let mut out = Vec::with_capacity(players.len());
        for player in players {
            let snapshot = block_on(&services.handle, player.snapshot());
            out.push(snapshot_json(snapshot, &services.codecs));
        }
        return Ok(json!({ "players": out }));
    }
    let guild_id = parse_guild(params)?;
    let player = match method {
        "player.create" | "player.update" | "player.play" => {
            let runtime = runtime_for(manager, services, session_id);
            services
                .sessions
                .get_or_create_player(session_id, guild_id, runtime)
                .ok_or_else(|| format!("session {session_id} not found"))?
        }
        _ => services
            .sessions
            .get_player(session_id, guild_id)
            .ok_or_else(|| format!("player {guild_id} in session {session_id} not found"))?,
    };

    match method {
        "player.create" | "player.update" => {
            apply_update(&services.handle, &player, services, params)?;
            let snapshot = block_on(&services.handle, player.snapshot());
            Ok(snapshot_json(snapshot, &services.codecs))
        }
        "player.play" => {
            let track = block_on(&services.handle, resolve_track(services, params))?;
            let start_ms = params.get("startTime").and_then(Value::as_u64);
            let end_ms = params.get("endTime").and_then(Value::as_u64);
            let pause = params.get("pause").and_then(Value::as_bool).unwrap_or(false);
            block_on(&services.handle, player.play(track, start_ms, end_ms, pause))?;
            let snapshot = block_on(&services.handle, player.snapshot());
            Ok(snapshot_json(snapshot, &services.codecs))
        }
        "player.stop" => {
            block_on(&services.handle, player.stop());
            let snapshot = block_on(&services.handle, player.snapshot());
            Ok(snapshot_json(snapshot, &services.codecs))
        }
        "player.seek" => {
            let position = params
                .get("position")
                .and_then(Value::as_u64)
                .ok_or_else(|| String::from("position is required"))?;
            block_on(&services.handle, player.seek(position))?;
            Ok(json!({ "position": position }))
        }
        "player.setPaused" => {
            let paused = params
                .get("paused")
                .and_then(Value::as_bool)
                .ok_or_else(|| String::from("paused is required"))?;
            player.set_paused(paused);
            Ok(json!({ "paused": paused }))
        }
        "player.setVolume" => {
            let volume = params
                .get("volume")
                .and_then(Value::as_u64)
                .ok_or_else(|| String::from("volume is required"))?;
            let volume = u16::try_from(volume.min(u64::from(u16::MAX))).unwrap_or(u16::MAX);
            player.set_volume(volume);
            Ok(json!({ "volume": volume }))
        }
        "player.destroy" => {
            let removed = services.sessions.remove_player(session_id, guild_id);
            if let Some(player) = removed {
                block_on(&services.handle, player.shutdown());
                Ok(json!({ "destroyed": true }))
            } else {
                Ok(json!({ "destroyed": false }))
            }
        }
        "player.get" => {
            let snapshot = block_on(&services.handle, player.snapshot());
            Ok(snapshot_json(snapshot, &services.codecs))
        }
        _ => Err(format!("unhandled player method {method}")),
    }
}

fn apply_update(
    handle: &tokio::runtime::Handle,
    player: &std::sync::Arc<GuildPlayer>,
    services: &HostServices,
    params: &Value,
) -> Result<(), String> {
    let track = params
        .get("encodedTrack")
        .and_then(Value::as_str)
        .or_else(|| params.get("identifier").and_then(Value::as_str))
        .filter(|value| !value.trim().is_empty());
    if track.is_some() {
        let resolved = block_on(handle, resolve_track(services, params))?;
        let start_ms = params.get("startTime").and_then(Value::as_u64);
        let end_ms = params.get("endTime").and_then(Value::as_u64);
        let pause = params.get("pause").and_then(Value::as_bool).unwrap_or(false);
        block_on(handle, player.play(resolved, start_ms, end_ms, pause))?;
    }
    if params.get("stop").and_then(Value::as_bool) == Some(true) {
        block_on(handle, player.stop());
    }
    if let Some(paused) = params.get("paused").and_then(Value::as_bool) {
        player.set_paused(paused);
    }
    if let Some(volume) = params.get("volume").and_then(Value::as_u64) {
        player.set_volume(u16::try_from(volume.min(65_535)).unwrap_or(u16::MAX));
    }
    if let Some(position) = params.get("position").and_then(Value::as_u64) {
        block_on(handle, player.seek(position))?;
    }
    match params.get("endTime") {
        Some(Value::Null) => player.set_end_time(None),
        Some(value) => {
            if let Some(end) = value.as_u64() {
                player.set_end_time(Some(end));
            }
        }
        None => {}
    }
    Ok(())
}

fn runtime_for(
    manager: &PluginManager,
    services: &HostServices,
    session_id: &str,
) -> PlayerRuntime {
    PlayerRuntime {
        sources: services.sources.clone(),
        codecs: services.codecs.clone(),
        sessions: services.sessions.clone(),
        audio_bus: manager.audio_bus(),
        metrics: services.metrics.clone(),
        scheduler: services.scheduler.clone(),
        session_id: session_id.to_owned(),
        bitrate: services.bitrate,
        connect_timeout: services.connect_timeout,
        default_crossfade: services.default_crossfade,
        frame_buffer_duration: services.frame_buffer_duration,
        start: services.start,
        stuck_threshold: services.stuck_threshold,
        plugins: services.plugins.clone(),
    }
}

async fn resolve_track(services: &HostServices, params: &Value) -> Result<Track, String> {
    if let Some(encoded) = params
        .get("encodedTrack")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        return match decode(encoded, &services.codecs) {
            Ok(DecodeTrack::Track(track)) => Ok(track),
            Ok(_) => Err(String::from("unsupported encoded track version")),
            Err(err) => Err(format!("invalid encoded track: {err}")),
        };
    }
    let Some(identifier) = params
        .get("identifier")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
    else {
        return Err(String::from("encodedTrack or identifier is required"));
    };
    match services.sources.load(identifier).await {
        LoadOutcome::Track(mut track) => {
            if let Some(plugins) = services.plugins.upgrade() {
                plugins.modify_track_plugin_info(&mut track);
            }
            Ok(track)
        }
        LoadOutcome::Search(mut tracks) if !tracks.is_empty() => {
            let mut track = tracks.remove(0);
            if let Some(plugins) = services.plugins.upgrade() {
                plugins.modify_track_plugin_info(&mut track);
            }
            Ok(track)
        }
        LoadOutcome::Playlist(playlist) if !playlist.tracks().is_empty() => {
            let mut track = playlist.tracks()[0].make_clone();
            if let Some(plugins) = services.plugins.upgrade() {
                plugins.modify_track_plugin_info(&mut track);
            }
            Ok(track)
        }
        LoadOutcome::Search(_) | LoadOutcome::Playlist(_) | LoadOutcome::Empty => {
            Err(String::from("no track found"))
        }
        LoadOutcome::Error { message, .. } => Err(message),
    }
}

fn snapshot_json(snapshot: PlayerSnapshot, codecs: &TrackCodecs) -> Value {
    let encode_track = |track: Option<kairo_core::track::TrackSnapshot>| {
        track
            .and_then(|snapshot| encode_snapshot(&snapshot, codecs).ok())
            .and_then(|response| serde_json::to_value(response).ok())
            .unwrap_or(Value::Null)
    };
    json!({
        "track": encode_track(snapshot.track),
        "nextTrack": encode_track(snapshot.next_track),
        "position": snapshot.position,
        "volume": snapshot.volume,
        "paused": snapshot.paused,
        "connected": snapshot.connected,
        "ping": snapshot.ping,
        "voice": snapshot.voice,
        "filters": snapshot.filters,
        "crossfade": snapshot.crossfade,
    })
}

fn require_str<'a>(params: &'a Value, key: &str) -> Result<&'a str, String> {
    params
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("{key} is required"))
}

fn parse_guild(params: &Value) -> Result<GuildId, String> {
    let value = params.get("guildId").ok_or_else(|| String::from("guildId is required"))?;
    let raw = match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => return Err(String::from("guildId must be a string or number")),
    };
    GuildId::parse(raw.trim()).ok_or_else(|| format!("invalid guildId {raw}"))
}

fn block_on<F: Future>(handle: &tokio::runtime::Handle, future: F) -> F::Output {
    if tokio::runtime::Handle::try_current().is_ok() {
        tokio::task::block_in_place(|| handle.block_on(future))
    } else {
        handle.block_on(future)
    }
}

#[allow(dead_code)]
fn _type_anchor(_: Duration, _: Scheduler, _: Bitrate, _: Map<String, Value>, _: PluginConfig) {}
