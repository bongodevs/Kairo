use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, interval_at};

use super::AppState;
use super::session::{SessionSink, SessionStore, UpdateQueue};
use crate::rest::authorize_secret;
use crate::telemetry::stats;

const SESSION_ID_LEN: usize = 16;
const ACCEPT_BELOW: u8 = 36 * 7;
const MAX_ID_ATTEMPTS: u32 = 128;
const OUTBOUND_EVENTS: usize = 64;
const STATS_INTERVAL: Duration = Duration::from_secs(60);
const PING_INTERVAL: Duration = Duration::from_secs(20);
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_UNACKED_PINGS: u8 = 2;

const SESSION_ID_ALPHABET: [u8; 36] = {
    let mut pool = [0u8; 36];
    let mut i = 0;
    while i < 26 {
        pool[i] = b'a' + i as u8;
        i += 1;
    }
    while i < 36 {
        pool[i] = b'0' + (i - 26) as u8;
        i += 1;
    }
    pool
};

fn header<'h>(headers: &'h HeaderMap, name: &'static str) -> Option<&'h str> {
    headers.get(HeaderName::from_static(name)).and_then(|v| v.to_str().ok())
}

fn parse_user_id(raw: Option<&str>) -> Option<u64> {
    let parsed = raw?.parse::<i64>().ok()?;
    u64::try_from(parsed).ok().filter(|&id| id != 0)
}

fn generate_session_id() -> Option<String> {
    let mut id = String::with_capacity(SESSION_ID_LEN);
    let mut buf = [0u8; 16];
    while id.len() < SESSION_ID_LEN {
        getrandom::fill(&mut buf).ok()?;
        for &byte in &buf {
            if byte < ACCEPT_BELOW {
                id.push(SESSION_ID_ALPHABET[usize::from(byte % 36)] as char);
                if id.len() == SESSION_ID_LEN {
                    break;
                }
            }
        }
    }
    Some(id)
}

fn reserve_unique_id(store: &SessionStore, user_id: u64) -> Option<String> {
    for _ in 0..MAX_ID_ATTEMPTS {
        let candidate = generate_session_id()?;
        if store.reserve_for(&candidate, user_id) {
            return Some(candidate);
        }
    }
    None
}

pub(crate) async fn websocket(
    State(state): State<AppState>,
    ConnectInfo(remote): ConnectInfo<SocketAddr>,
    ws: WebSocketUpgrade,
    headers: HeaderMap,
) -> Response {
    if !authorize_secret(header(&headers, "authorization"), state.password()) {
        tracing::warn!(remote = %remote.ip(), "websocket authorization failed");
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let Some(user_id) = parse_user_id(header(&headers, "user-id")) else {
        tracing::warn!(remote = %remote.ip(), "websocket missing or invalid User-Id");
        return StatusCode::BAD_REQUEST.into_response();
    };

    let client_name = header(&headers, "client-name").map(str::to_owned);
    let (session_id, resumed) = match header(&headers, "session-id") {
        Some(id) if state.sessions.begin_resume(id) => (id.to_owned(), true),
        _ => match reserve_unique_id(&state.sessions, user_id) {
            Some(id) => (id, false),
            None => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        },
    };

    let failed_sessions = Arc::clone(&state.sessions);
    let failed_id = session_id.clone();
    let mut response = ws
        .on_failed_upgrade(move |err| {
            tracing::debug!(session_id = %failed_id, %err, "websocket upgrade failed");
            if let Some(closed) = failed_sessions.close_or_pause(&failed_id, Vec::new()) {
                tokio::spawn(closed.shutdown());
            }
        })
        .on_upgrade(move |socket| async move {
            let (tx, rx) = mpsc::channel(OUTBOUND_EVENTS);
            let updates = Arc::new(UpdateQueue::default());
            let (cancel_tx, cancel_rx) = watch::channel(None);
            let sink =
                SessionSink { messages: tx, updates: Arc::clone(&updates), cancel: cancel_tx };
            if !state.sessions.attach_sink(&session_id, sink) {
                return;
            }
            state.metrics.record_ws_connect(resumed);
            tracing::info!(
                session_id = %session_id,
                user_id,
                resumed,
                client_name = client_name.as_deref().unwrap_or("unknown"),
                "websocket session connected"
            );
            run_socket(socket, state, session_id, resumed, rx, updates, cancel_rx).await;
        });
    if let Ok(value) = HeaderValue::from_str(if resumed { "true" } else { "false" }) {
        response.headers_mut().insert(HeaderName::from_static("session-resumed"), value);
    }
    response
}

async fn send_ws(socket: &mut WebSocket, session_id: &str, msg: Message) -> bool {
    match tokio::time::timeout(SEND_TIMEOUT, socket.send(msg)).await {
        Ok(Ok(())) => true,
        Ok(Err(err)) => {
            tracing::debug!(session_id = %session_id, %err, "websocket send failed");
            false
        }
        Err(_) => {
            tracing::warn!(
                session_id = %session_id,
                timeout_secs = SEND_TIMEOUT.as_secs(),
                "websocket send timed out"
            );
            false
        }
    }
}

async fn flush_backlog(
    socket: &mut WebSocket,
    session_id: &str,
    backlog: Vec<String>,
) -> Option<Vec<String>> {
    let mut iter = backlog.into_iter();
    while let Some(msg) = iter.next() {
        if !send_ws(socket, session_id, Message::Text(Utf8Bytes::from(msg.clone()))).await {
            let mut remaining = vec![msg];
            remaining.extend(iter);
            return Some(remaining);
        }
    }
    None
}

fn collect_unsent(first: Vec<String>, rx: &mut mpsc::Receiver<String>) -> Vec<String> {
    rx.close();
    let mut unsent = first;
    while let Ok(msg) = rx.try_recv() {
        unsent.push(msg);
    }
    unsent
}

async fn run_socket(
    mut socket: WebSocket,
    state: AppState,
    session_id: String,
    resumed: bool,
    mut rx: mpsc::Receiver<String>,
    updates: Arc<UpdateQueue>,
    mut cancel_rx: watch::Receiver<Option<String>>,
) {
    let ready = Utf8Bytes::from(format!(
        "{{\"op\":\"ready\",\"resumed\":{resumed},\"sessionId\":\"{session_id}\"}}"
    ));
    if !send_ws(&mut socket, &session_id, Message::Text(ready)).await {
        let unsent = collect_unsent(Vec::new(), &mut rx);
        cleanup_session(&state, &session_id, unsent).await;
        return;
    }

    if resumed {
        let backlog = state.sessions.take_backlog(&session_id);
        if let Some(remaining) = flush_backlog(&mut socket, &session_id, backlog).await {
            let unsent = collect_unsent(remaining, &mut rx);
            cleanup_session(&state, &session_id, unsent).await;
            return;
        }
        if let Some(players) = state.sessions.list_players(&session_id) {
            for player in players {
                if let Some(msg) = player.update_message().await
                    && !send_ws(&mut socket, &session_id, Message::Text(Utf8Bytes::from(msg))).await
                {
                    let unsent = collect_unsent(Vec::new(), &mut rx);
                    cleanup_session(&state, &session_id, unsent).await;
                    return;
                }
            }
        }
    }

    if let Some(stats_msg) = stats::stats_ws_message(&state)
        && !send_ws(&mut socket, &session_id, Message::Text(Utf8Bytes::from(stats_msg))).await
    {
        let unsent = collect_unsent(Vec::new(), &mut rx);
        cleanup_session(&state, &session_id, unsent).await;
        return;
    }

    let mut stats_tick = interval_at(Instant::now() + STATS_INTERVAL, STATS_INTERVAL);
    let mut ping_tick = interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
    let update_period = state.player_update_interval;
    let mut update_tick = interval_at(Instant::now() + update_period, update_period);
    let mut unacked_pings: u8 = 0;
    let mut unsent_head: Option<String> = None;

    'socket: loop {
        tokio::select! {
            _ = cancel_rx.changed() => {
                let reason = cancel_rx.borrow().clone().unwrap_or_default();
                let _ = send_ws(
                    &mut socket,
                    &session_id,
                    Message::Close(Some(CloseFrame {
                        code: 1000,
                        reason: Utf8Bytes::from(reason),
                    })),
                )
                .await;
                break 'socket;
            }
            Some(msg) = rx.recv() => {
                if !send_ws(&mut socket, &session_id, Message::Text(Utf8Bytes::from(msg.clone()))).await {
                    unsent_head = Some(msg);
                    break 'socket;
                }
            }
            _ = updates.notified() => {
                for msg in updates.drain() {
                    if !send_ws(&mut socket, &session_id, Message::Text(Utf8Bytes::from(msg))).await {
                        break 'socket;
                    }
                }
            }
            _ = stats_tick.tick() => {
                if let Some(msg) = stats::stats_ws_message(&state)
                    && !send_ws(&mut socket, &session_id, Message::Text(Utf8Bytes::from(msg))).await
                {
                    break 'socket;
                }
            }
            _ = ping_tick.tick() => {
                if unacked_pings >= MAX_UNACKED_PINGS {
                    tracing::warn!(session_id = %session_id, "websocket keepalive timed out");
                    break 'socket;
                }
                unacked_pings = unacked_pings.saturating_add(1);
                if !send_ws(&mut socket, &session_id, Message::Ping(Bytes::new())).await {
                    break 'socket;
                }
            }
            _ = update_tick.tick() => {
                if let Some(players) = state.sessions.list_players(&session_id) {
                    for player in players {
                        if player.has_active_track()
                            && let Some(msg) = player.update_message().await
                            && !send_ws(&mut socket, &session_id, Message::Text(Utf8Bytes::from(msg))).await
                        {
                            break 'socket;
                        }
                    }
                }
            }
            inbound = socket.recv() => {
                match inbound {
                    Some(Ok(Message::Ping(data))) => {
                        unacked_pings = 0;
                        if !send_ws(&mut socket, &session_id, Message::Pong(data)).await {
                            break 'socket;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break 'socket,
                    Some(Ok(_)) => {
                        unacked_pings = 0;
                    }
                }
            }
        }
    }

    let unsent = collect_unsent(unsent_head.into_iter().collect(), &mut rx);
    cleanup_session(&state, &session_id, unsent).await;
}

async fn cleanup_session(state: &AppState, session_id: &str, unsent: Vec<String>) {
    state.metrics.record_ws_disconnect();
    if let Some(closed) = state.sessions.close_or_pause(session_id, unsent) {
        closed.shutdown().await;
    }
}

#[cfg(test)]
mod tests;
