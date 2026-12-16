use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};

use async_trait::async_trait;
use kairo_core::Millis;
use kairo_core::track::Track;
use serde_json::json;
use songbird::events::context_data::DisconnectReason;
use songbird::events::{Event, EventContext, EventHandler};
use songbird::model::CloseCode;
use songbird::tracks::PlayMode;

use super::GuildId;
use super::player::GuildPlayer;
use crate::tracks::encode_snapshot;
use crate::utils::{locked, now_millis};

pub(crate) struct TrackEndHandler {
    pub(crate) player: Weak<GuildPlayer>,
    pub(crate) generation: u64,
    pub(crate) track: Track,
    pub(crate) end_reason: Arc<Mutex<Option<&'static str>>>,
    pub(crate) end_emitted: Arc<AtomicBool>,
}

#[async_trait]
impl EventHandler for TrackEndHandler {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let Some(player) = self.player.upgrade() else {
            return Some(Event::Cancel);
        };
        if self.end_emitted.load(Ordering::Acquire) {
            return Some(Event::Cancel);
        }
        let reason = locked(&self.end_reason).take().unwrap_or_else(|| match ctx {
            EventContext::Track(tracks)
                if tracks
                    .first()
                    .is_some_and(|(s, _)| matches!(s.playing, PlayMode::Errored(_))) =>
            {
                "loadFailed"
            }
            _ => "finished",
        });

        player.handle_track_end(self.generation, &self.track, &self.end_emitted, reason).await;
        Some(Event::Cancel)
    }
}

pub(crate) struct TrackErrorHandler {
    pub(crate) player: Weak<GuildPlayer>,
    pub(crate) track: Track,
    pub(crate) end_reason: Arc<Mutex<Option<&'static str>>>,
}

#[async_trait]
impl EventHandler for TrackErrorHandler {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let Some(player) = self.player.upgrade() else {
            return Some(Event::Cancel);
        };
        *locked(&self.end_reason) = Some("loadFailed");
        let message = match ctx {
            EventContext::Track(tracks) => tracks
                .first()
                .and_then(|(s, _)| match &s.playing {
                    PlayMode::Errored(err) => Some(format!("{err:?}")),
                    _ => None,
                })
                .unwrap_or_else(|| String::from("track playback failed")),
            _ => String::from("track playback failed"),
        };
        player.emit_track_exception(&self.track, &message).await;
        None
    }
}

pub(crate) struct TrackWatchHandler {
    pub(crate) player: Weak<GuildPlayer>,
    pub(crate) generation: u64,
    pub(crate) end_ms: Arc<Mutex<Option<u64>>>,
    pub(crate) end_reason: Arc<Mutex<Option<&'static str>>>,
}

#[async_trait]
impl EventHandler for TrackWatchHandler {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let Some(player) = self.player.upgrade() else {
            return Some(Event::Cancel);
        };
        let EventContext::Track(tracks) = ctx else {
            return None;
        };
        let (state, handle) = tracks.first()?;
        let pos_ms = u64::try_from(state.position.as_millis()).unwrap_or(0);
        if let Some(limit) = *locked(&self.end_ms)
            && pos_ms >= limit
        {
            *locked(&self.end_reason) = Some("finished");
            let _ = handle.stop();
            return Some(Event::Cancel);
        }
        player.arm_crossfade_if_due(self.generation, pos_ms);
        None
    }
}

pub(crate) struct DriverDisconnectHandler {
    pub(crate) player: Weak<GuildPlayer>,
}

#[async_trait]
impl EventHandler for DriverDisconnectHandler {
    async fn act(&self, ctx: &EventContext<'_>) -> Option<Event> {
        let Some(player) = self.player.upgrade() else {
            return Some(Event::Cancel);
        };
        player.mark_disconnected();
        if let EventContext::DriverDisconnect(data) = ctx {
            let (code, reason, by_remote) = disconnect_details(data.reason);
            let msg = json!({
                "op": "event",
                "type": "WebSocketClosedEvent",
                "guildId": player.guild_id().to_string(),
                "code": code,
                "reason": reason,
                "byRemote": by_remote,
            })
            .to_string();
            player.send_lifecycle(msg).await;
        }
        None
    }
}

fn close_reason(code: CloseCode) -> &'static str {
    match code {
        CloseCode::UnknownOpcode => "Unknown opcode",
        CloseCode::InvalidPayload => "Failed to decode payload",
        CloseCode::NotAuthenticated => "Not authenticated",
        CloseCode::AuthenticationFailed => "Authentication failed",
        CloseCode::AlreadyAuthenticated => "Already authenticated",
        CloseCode::SessionInvalid => "Session no longer valid",
        CloseCode::SessionTimeout => "Session timeout",
        CloseCode::ServerNotFound => "Server not found",
        CloseCode::UnknownProtocol => "Unknown protocol",
        CloseCode::Disconnected => "Disconnected",
        CloseCode::VoiceServerCrash => "Voice server crashed",
        CloseCode::UnknownEncryptionMode => "Unknown encryption mode",
        CloseCode::DaveProtocolRequired => "DAVE protocol required",
        CloseCode::BadRequest => "Bad request",
        CloseCode::RateLimited => "Disconnected due to rate limit",
        CloseCode::CallTerminated => "Call terminated",
    }
}

fn disconnect_details(reason: Option<DisconnectReason>) -> (u16, &'static str, bool) {
    match reason {
        Some(DisconnectReason::WsClosed(Some(code))) => (code as u16, close_reason(code), true),
        Some(DisconnectReason::WsClosed(None)) => (1006, "WebSocket connection closed", true),
        Some(DisconnectReason::TimedOut) => (1006, "Voice connection timed out", true),
        Some(DisconnectReason::Io) => (1006, "Voice connection I/O error", true),
        Some(DisconnectReason::ProtocolViolation) => (1002, "Voice protocol violation", true),
        Some(DisconnectReason::Internal) => (1011, "Internal voice driver error", false),
        Some(DisconnectReason::AttemptDiscarded) => (1000, "Connection attempt superseded", false),
        Some(DisconnectReason::Requested) | None => (1000, "Disconnected", false),
        Some(_) => (1000, "Disconnected", false),
    }
}

pub(crate) fn encode_player_update(
    guild_id: GuildId,
    position: u64,
    connected: bool,
    ping: i64,
) -> Option<String> {
    serde_json::to_string(&json!({
        "op": "playerUpdate",
        "guildId": guild_id.to_string(),
        "state": {
            "time": now_millis(),
            "position": position,
            "connected": connected,
            "ping": ping,
        }
    }))
    .ok()
}

impl GuildPlayer {
    pub(super) async fn emit_track_start(&self, track: &Track, pos_ms: u64) {
        let snapshot = track.snapshot(Millis::new(pos_ms));
        if let Ok(wire_track) = encode_snapshot(&snapshot, self.codecs()) {
            let msg = json!({
                "op": "event",
                "type": "TrackStartEvent",
                "guildId": self.guild_id.to_string(),
                "track": wire_track,
            })
            .to_string();
            self.send_lifecycle(msg).await;
        }
    }

    pub(super) async fn emit_track_end(&self, track: &Track, reason: &'static str) {
        let snap = track.snapshot(track.initial_position());
        if let Ok(wire_track) = encode_snapshot(&snap, self.codecs()) {
            let msg = json!({
                "op": "event",
                "type": "TrackEndEvent",
                "guildId": self.guild_id.to_string(),
                "track": wire_track,
                "reason": reason,
            })
            .to_string();
            self.send_lifecycle(msg).await;
        }
    }

    pub(super) async fn emit_track_exception(&self, track: &Track, message: &str) {
        let snap = track.snapshot(track.initial_position());
        if let Ok(wire_track) = encode_snapshot(&snap, self.codecs()) {
            let payload = json!({
                "op": "event",
                "type": "TrackExceptionEvent",
                "guildId": self.guild_id.to_string(),
                "track": wire_track,
                "exception": {
                    "message": message,
                    "severity": "common",
                    "cause": message,
                },
            })
            .to_string();
            self.send_lifecycle(payload).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disconnect_details_maps_close_codes_and_remote_failures() {
        assert_eq!(
            disconnect_details(Some(DisconnectReason::WsClosed(Some(CloseCode::SessionInvalid)))),
            (4006, "Session no longer valid", true)
        );
        assert_eq!(
            disconnect_details(Some(DisconnectReason::WsClosed(Some(CloseCode::Disconnected)))),
            (4014, "Disconnected", true)
        );
        assert_eq!(
            disconnect_details(Some(DisconnectReason::WsClosed(None))),
            (1006, "WebSocket connection closed", true)
        );
        assert_eq!(
            disconnect_details(Some(DisconnectReason::TimedOut)),
            (1006, "Voice connection timed out", true)
        );
        assert_eq!(
            disconnect_details(Some(DisconnectReason::Io)),
            (1006, "Voice connection I/O error", true)
        );
        assert_eq!(
            disconnect_details(Some(DisconnectReason::Requested)),
            (1000, "Disconnected", false)
        );
        assert_eq!(disconnect_details(None), (1000, "Disconnected", false));
    }
}
