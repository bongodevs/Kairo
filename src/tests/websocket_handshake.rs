//! The handshake contract: guards, session ids, `ready`, and resume on reconnect.

use super::*;
use crate::players::GuildId;
#[test]
fn handshake_authorization() {
    // A password must be presented and match.
    assert!(authorize_handshake(Some("letmein"), Some("letmein")));
    assert!(!authorize_handshake(Some("wrong"), Some("letmein")));
    assert!(!authorize_handshake(None, Some("letmein")));
    // Unconfigured server: no header is admitted, a header is not.
    assert!(authorize_handshake(None, None));
    assert!(!authorize_handshake(Some("anything"), None));
}

#[test]
fn user_id_must_be_nonzero_numeric() {
    assert!(is_valid_user_id(Some("170939974227541168")));
    assert!(!is_valid_user_id(Some("-5")), "Discord ids are unsigned; never normalize a sign");
    assert!(!is_valid_user_id(Some("0")));
    assert!(!is_valid_user_id(Some("")));
    assert!(!is_valid_user_id(Some("abc")));
    assert!(!is_valid_user_id(None));
}

#[test]
fn session_id_is_sixteen_alphanumeric_chars() {
    let id = generate_session_id().unwrap();
    assert_eq!(id.len(), SESSION_ID_LEN);
    assert!(id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()));
    // Successive ids are distinct (probabilistic, but 36^16 makes a repeat impossible here).
    assert_ne!(id, generate_session_id().unwrap());
}

#[test]
fn ready_frame_is_exact_json() {
    assert_eq!(
        ready_frame("abc123", false).as_str(),
        "{\"op\":\"ready\",\"resumed\":false,\"sessionId\":\"abc123\"}"
    );
    assert_eq!(
        ready_frame("abc123", true).as_str(),
        "{\"op\":\"ready\",\"resumed\":true,\"sessionId\":\"abc123\"}"
    );
}

#[tokio::test]
async fn wrong_password_is_unauthorized() {
    let (addr, _store) = spawn(Some("letmein")).await;
    let err =
        connect_async(request(addr, Some("nope"), Some("123"))).await.expect_err("should reject");
    assert_eq!(rejected_status(err), HttpStatus::UNAUTHORIZED);
}

#[tokio::test]
async fn missing_user_id_is_bad_request() {
    let (addr, _store) = spawn(Some("letmein")).await;
    let err = connect_async(request(addr, Some("letmein"), None)).await.expect_err("should reject");
    assert_eq!(rejected_status(err), HttpStatus::BAD_REQUEST);
}

#[tokio::test]
async fn negative_user_id_is_bad_request() {
    let (addr, _store) = spawn(Some("letmein")).await;
    let err =
        connect_async(request(addr, Some("letmein"), Some("-5"))).await.expect_err("should reject");
    assert_eq!(rejected_status(err), HttpStatus::BAD_REQUEST);
}

#[tokio::test]
async fn zero_user_id_is_bad_request() {
    let (addr, _store) = spawn(Some("letmein")).await;
    let err =
        connect_async(request(addr, Some("letmein"), Some("0"))).await.expect_err("should reject");
    assert_eq!(rejected_status(err), HttpStatus::BAD_REQUEST);
}

#[tokio::test]
async fn handshake_carries_session_resumed_false() {
    let (addr, _store) = spawn(Some("letmein")).await;
    let req = request(addr, Some("letmein"), Some("123"));
    let (_stream, response) = connect_async(req).await.expect("handshake");
    let resumed = response.headers().get("Session-Resumed").and_then(|v| v.to_str().ok());
    assert_eq!(resumed, Some("false"));
    assert_eq!(
        response.headers().get("Lavalink-Api-Version").and_then(|v| v.to_str().ok()),
        Some("4")
    );
}

#[tokio::test]
async fn no_password_admits_a_headerless_client() {
    let (addr, _store) = spawn(None).await;
    let mut stream = connect_async(request(addr, None, Some("123"))).await.expect("handshake").0;
    let frame = stream.next().await.expect("a frame").expect("open");
    assert!(frame.into_text().unwrap().as_str().contains("\"op\":\"ready\""));

    // With a password absent, presenting any Authorization is rejected.
    let err =
        connect_async(request(addr, Some("x"), Some("123"))).await.expect_err("should reject");
    assert_eq!(rejected_status(err), HttpStatus::UNAUTHORIZED);
}

#[tokio::test]
async fn reconnect_resumes_a_parked_session_and_reuses_its_id() {
    let (addr, store) = spawn(Some("letmein")).await;
    // Park a resumable session under a known id, as a client would after PATCH + disconnect.
    let id = "resume1234567890";
    store.reserve(id);
    store
        .create_player(
            id,
            GuildId::new(42),
            player::source::Sources::new(),
            Arc::new(player::track::codec::TrackCodecs::new()),
            player::playback::PlayerConfig::default(),
        )
        .expect("create player")
        .expect("session");
    store.update(id, Some(true), Some(60));
    store.close(id); // open -> paused
    assert_eq!(store.paused(), 1);

    let mut req = request(addr, Some("letmein"), Some("123"));
    req.headers_mut().insert(HeaderName::from_static("session-id"), HeaderValue::from_static(id));
    let (mut stream, response) = connect_async(req).await.expect("handshake");
    assert_eq!(
        response.headers().get("Session-Resumed").and_then(|v| v.to_str().ok()),
        Some("true"),
        "a matching paused id resumes"
    );

    let ready: serde_json::Value = serde_json::from_str(
        stream.next().await.expect("a frame").expect("open").into_text().unwrap().as_str(),
    )
    .unwrap();
    assert_eq!(ready["op"], "ready");
    assert_eq!(ready["resumed"], true);
    assert_eq!(ready["sessionId"], id, "the id is reused, not regenerated");
    assert_eq!(store.live(), 1, "the resumed session is open again");

    let update: serde_json::Value = serde_json::from_str(
        stream.next().await.expect("player update").expect("open").into_text().unwrap().as_str(),
    )
    .unwrap();
    assert_eq!(update["op"], "playerUpdate");
    assert_eq!(update["guildId"], "42");
    assert_eq!(update["state"]["position"], 0);
    assert_eq!(update["state"]["connected"], false);
    assert_eq!(update["state"]["ping"], -1);

    let stats: serde_json::Value = serde_json::from_str(
        stream.next().await.expect("stats").expect("open").into_text().unwrap().as_str(),
    )
    .unwrap();
    assert_eq!(stats["op"], "stats");

    // Disconnecting re-parks it, because it is still resumable.
    drop(stream);
    for _ in 0..100 {
        if store.live() == 0 && store.paused() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(store.live(), 0);
    assert_eq!(store.paused(), 1, "a resumed resumable session re-pauses on close");
}

#[tokio::test]
async fn an_unknown_session_id_falls_back_to_a_fresh_session() {
    let (addr, _store) = spawn(Some("letmein")).await;
    let mut req = request(addr, Some("letmein"), Some("123"));
    req.headers_mut().insert(
        HeaderName::from_static("session-id"),
        HeaderValue::from_static("not-a-parked-session"),
    );
    let (mut stream, response) = connect_async(req).await.expect("handshake");
    assert_eq!(
        response.headers().get("Session-Resumed").and_then(|v| v.to_str().ok()),
        Some("false"),
        "an unknown id does not resume"
    );

    let ready: serde_json::Value = serde_json::from_str(
        stream.next().await.expect("a frame").expect("open").into_text().unwrap().as_str(),
    )
    .unwrap();
    assert_eq!(ready["resumed"], false);
    assert_eq!(
        ready["sessionId"].as_str().unwrap().len(),
        SESSION_ID_LEN,
        "a fresh id is minted instead"
    );
}

#[tokio::test]
async fn the_same_user_can_hold_several_independent_sessions() {
    let (addr, store) = spawn(Some("letmein")).await;
    let mut first = connect(addr).await;
    let mut second = connect(addr).await;
    let first_ready = next_json(&mut first).await;
    let second_ready = next_json(&mut second).await;

    assert_ne!(first_ready["sessionId"], second_ready["sessionId"]);
    assert_eq!(store.live(), 2);
}

#[tokio::test]
async fn a_live_session_id_does_not_replace_its_connection() {
    let (addr, store) = spawn(Some("letmein")).await;
    let mut first = connect(addr).await;
    let first_ready = next_json(&mut first).await;
    let first_id = first_ready["sessionId"].as_str().expect("session id").to_owned();

    let mut req = request(addr, Some("letmein"), Some("170939974227541168"));
    req.headers_mut().insert(
        HeaderName::from_static("session-id"),
        HeaderValue::from_str(&first_id).expect("session id header"),
    );
    let (mut second, response) = connect_async(req).await.expect("second handshake");
    let second_ready = next_json(&mut second).await;

    assert_eq!(
        response.headers().get("Session-Resumed").and_then(|value| value.to_str().ok()),
        Some("false")
    );
    assert_eq!(second_ready["resumed"], false);
    assert_ne!(second_ready["sessionId"], first_id);
    assert_eq!(store.live(), 2);
}

#[tokio::test]
async fn an_expired_session_id_starts_a_fresh_session() {
    let (addr, store) = spawn(Some("letmein")).await;
    let expired = "expired123456789";
    assert!(store.reserve(expired));
    assert_eq!(store.update(expired, Some(true), Some(0)), Some((true, 0)));
    store.close(expired);
    for _ in 0..100 {
        if store.paused() == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    assert_eq!(store.paused(), 0);

    let mut req = request(addr, Some("letmein"), Some("123"));
    req.headers_mut()
        .insert(HeaderName::from_static("session-id"), HeaderValue::from_static(expired));
    let (mut stream, response) = connect_async(req).await.expect("fresh handshake");
    let ready = next_json(&mut stream).await;

    assert_eq!(
        response.headers().get("Session-Resumed").and_then(|value| value.to_str().ok()),
        Some("false")
    );
    assert_eq!(ready["resumed"], false);
    assert_ne!(ready["sessionId"], expired);
}

#[tokio::test]
async fn failed_websocket_upgrade_does_not_leak_live_session() {
    use std::io;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::task::{Context, Poll};
    use std::time::Duration;
    use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, ReadBuf};
    use tokio::net::{TcpListener, TcpStream};

    struct FailWriteIo(TcpStream, Arc<AtomicBool>);

    impl AsyncRead for FailWriteIo {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Pin::new(&mut self.0).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for FailWriteIo {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            if buf.starts_with(b"HTTP/1.1 101") {
                self.1.store(true, Ordering::SeqCst);
            }
            Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, "client gone before 101")))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::Error::new(io::ErrorKind::BrokenPipe, "client gone before 101")))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    struct FailWriteListener(TcpListener, Arc<AtomicBool>);

    impl axum::serve::Listener for FailWriteListener {
        type Io = FailWriteIo;
        type Addr = std::net::SocketAddr;

        async fn accept(&mut self) -> (Self::Io, Self::Addr) {
            let (stream, addr) = self.0.accept().await.expect("accept");
            (FailWriteIo(stream, Arc::clone(&self.1)), addr)
        }

        fn local_addr(&self) -> io::Result<Self::Addr> {
            self.0.local_addr()
        }
    }

    let saw_101 = Arc::new(AtomicBool::new(false));
    let state = crate::test_support::app_state(Some("letmein"));
    let sessions = Arc::clone(&state.sessions);
    let app = crate::app::router(state).layer(axum::Extension(axum::extract::ConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 12345)),
    )));
    let tcp = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = tcp.local_addr().expect("addr");
    tokio::spawn({
        let saw_101 = Arc::clone(&saw_101);
        async move {
            let _ = axum::serve(FailWriteListener(tcp, saw_101), app.into_make_service()).await;
        }
    });

    let mut stream = TcpStream::connect(address).await.expect("connect");
    let req = format!(
        "GET /v4/websocket HTTP/1.1\r\n\
         Host: {address}\r\n\
         Authorization: letmein\r\n\
         User-Id: 123\r\n\
         Client-Name: kairo-test/1.0\r\n\
         Connection: Upgrade\r\n\
         Upgrade: websocket\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.expect("write upgrade request");

    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(saw_101.load(Ordering::SeqCst), "handler must reach 101 Switching Protocols");
    assert_eq!(
        sessions.live(),
        0,
        "failed websocket upgrade leaked {} live session(s) in SessionStore",
        sessions.live()
    );
}

#[tokio::test]
async fn events_emitted_after_begin_resume_before_ready_write_are_delivered() {
    use futures_util::StreamExt;
    use std::io;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;
    use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::Notify;
    use tokio_tungstenite::WebSocketStream;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::protocol::Role;

    struct GateAfter101Io {
        stream: TcpStream,
        wrote_101: bool,
        saw_101: Arc<Notify>,
        open: Arc<AtomicBool>,
        waker: Arc<Mutex<Option<Waker>>>,
    }

    impl AsyncRead for GateAfter101Io {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            Pin::new(&mut self.stream).poll_read(cx, buf)
        }
    }

    impl AsyncWrite for GateAfter101Io {
        fn poll_write(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            if self.wrote_101 && !self.open.load(Ordering::Acquire) {
                *self.waker.lock().expect("waker lock") = Some(cx.waker().clone());
                return Poll::Pending;
            }
            let poll = Pin::new(&mut self.stream).poll_write(cx, buf);
            if matches!(poll, Poll::Ready(Ok(n)) if n > 0) && buf.starts_with(b"HTTP/1.1 101") {
                self.wrote_101 = true;
                self.saw_101.notify_one();
            }
            poll
        }

        fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.stream).poll_flush(cx)
        }

        fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Pin::new(&mut self.stream).poll_shutdown(cx)
        }
    }

    struct GateAfter101Listener {
        tcp: TcpListener,
        saw_101: Arc<Notify>,
        open: Arc<AtomicBool>,
        waker: Arc<Mutex<Option<Waker>>>,
    }

    impl axum::serve::Listener for GateAfter101Listener {
        type Io = GateAfter101Io;
        type Addr = std::net::SocketAddr;

        async fn accept(&mut self) -> (Self::Io, Self::Addr) {
            let (stream, addr) = self.tcp.accept().await.expect("accept");
            (
                GateAfter101Io {
                    stream,
                    wrote_101: false,
                    saw_101: Arc::clone(&self.saw_101),
                    open: Arc::clone(&self.open),
                    waker: Arc::clone(&self.waker),
                },
                addr,
            )
        }

        fn local_addr(&self) -> io::Result<Self::Addr> {
            self.tcp.local_addr()
        }
    }

    let state = crate::test_support::app_state(Some("letmein"));
    let sessions = Arc::clone(&state.sessions);
    assert!(sessions.reserve_for("resumable1234567", 123));
    sessions.update("resumable1234567", Some(true), Some(60));
    drop(sessions.close("resumable1234567"));
    assert!(sessions.is_paused("resumable1234567"));

    let saw_101 = Arc::new(Notify::new());
    let open = Arc::new(AtomicBool::new(false));
    let waker: Arc<Mutex<Option<Waker>>> = Arc::new(Mutex::new(None));
    let app = crate::app::router(state).layer(axum::Extension(axum::extract::ConnectInfo(
        std::net::SocketAddr::from(([127, 0, 0, 1], 12345)),
    )));
    let tcp = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = tcp.local_addr().expect("addr");
    tokio::spawn({
        let saw_101 = Arc::clone(&saw_101);
        let open = Arc::clone(&open);
        let waker = Arc::clone(&waker);
        async move {
            let _ = axum::serve(
                GateAfter101Listener { tcp, saw_101, open, waker },
                app.into_make_service(),
            )
            .await;
        }
    });

    let mut stream = TcpStream::connect(address).await.expect("connect");
    let req = format!(
        "GET /v4/websocket HTTP/1.1\r\n\
         Host: {address}\r\n\
         Authorization: letmein\r\n\
         User-Id: 123\r\n\
         Client-Name: kairo-test/1.0\r\n\
         Session-Id: resumable1234567\r\n\
         Connection: Upgrade\r\n\
         Upgrade: websocket\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Sec-WebSocket-Version: 13\r\n\r\n"
    );
    stream.write_all(req.as_bytes()).await.expect("write upgrade request");

    saw_101.notified().await;
    // Read HTTP 101 response headers so the raw socket starts cleanly at the first WS frame.
    let mut header_buf = Vec::new();
    let mut byte = [0u8; 1];
    while !header_buf.ends_with(b"\r\n\r\n") {
        let n = stream.read(&mut byte).await.expect("read 101");
        assert!(n > 0, "eof before 101 headers completed");
        header_buf.push(byte[0]);
    }
    let header_str = String::from_utf8_lossy(&header_buf);
    assert!(header_str.starts_with("HTTP/1.1 101"), "{header_str}");

    // Emit a lifecycle event while handle_connection is blocked before ready write completes.
    let expected_event = r#"{"op":"event","type":"TrackStartEvent","guildId":"1"}"#;
    sessions.send_lifecycle("resumable1234567", expected_event.to_owned()).await;

    open.store(true, Ordering::Release);
    if let Some(w) = waker.lock().expect("waker lock").take() {
        w.wake();
    }

    let mut ws = WebSocketStream::from_raw_socket(stream, Role::Client, None).await;
    let first = tokio::time::timeout(Duration::from_secs(1), ws.next())
        .await
        .expect("ready timeout")
        .expect("ready stream")
        .expect("ready frame");
    let Message::Text(ready_txt) = first else { panic!("expected ready text") };
    let ready: serde_json::Value = serde_json::from_str(&ready_txt).expect("ready json");
    assert_eq!(ready["op"], "ready");
    assert_eq!(ready["resumed"], true);
    assert_eq!(ready["sessionId"], "resumable1234567");

    let second = tokio::time::timeout(Duration::from_secs(1), ws.next())
        .await
        .expect("early lifecycle event was dropped")
        .expect("event stream")
        .expect("event frame");
    let Message::Text(event_txt) = second else { panic!("expected event text") };
    assert_eq!(event_txt.as_str(), expected_event);
}
