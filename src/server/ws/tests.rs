use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use super::*;
use crate::config::Config;
use crate::rest::ApiJson;

const SESSION: &str = "resume-fixture";

async fn text_frame(socket: &mut BufReader<TcpStream>) -> serde_json::Value {
    assert_eq!(socket.read_u8().await.unwrap(), 0x81, "expected a text frame");
    let size = match socket.read_u8().await.unwrap() {
        126 => usize::from(socket.read_u16().await.unwrap()),
        127 => usize::try_from(socket.read_u64().await.unwrap()).unwrap(),
        size => usize::from(size),
    };
    let mut payload = vec![0; size];
    socket.read_exact(&mut payload).await.unwrap();
    serde_json::from_slice(&payload).unwrap()
}

#[tokio::test]
async fn resume_sends_backlog_then_the_retained_idle_player_snapshot() {
    let mut state = AppState::from_config(&Config::default()).await.unwrap();
    state.password = None;
    assert!(state.sessions.reserve_for(SESSION, 1));
    let response = crate::rest::players::update_player(
        State(state.clone()),
        axum::extract::Path((SESSION.to_owned(), "1".into())),
        crate::rest::ApiQuery(Default::default()),
        ApiJson(Default::default()),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(state.sessions.set_resume(SESSION, Some(true), Some(60)), Some((true, 60)));
    assert!(
        state
            .sessions
            .close_or_pause(SESSION, vec![r#"{"op":"event","type":"fixture"}"#.into()])
            .is_none()
    );

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = crate::server::router(state);
    let server = tokio::spawn(async move {
        axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
            .await
            .unwrap();
    });
    let mut socket = BufReader::new(TcpStream::connect(addr).await.unwrap());
    let handshake = format!(
        "GET /v4/websocket HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: AAECAwQFBgcICQoLDA0ODw==\r\nSec-WebSocket-Version: 13\r\n\
         User-Id: 1\r\nSession-Id: {SESSION}\r\n\r\n"
    );
    socket.write_all(handshake.as_bytes()).await.unwrap();
    let mut line = String::new();
    socket.read_line(&mut line).await.unwrap();
    assert!(line.starts_with("HTTP/1.1 101"), "{line}");
    let mut resume_header = false;
    loop {
        line.clear();
        assert_ne!(socket.read_line(&mut line).await.unwrap(), 0);
        if line == "\r\n" {
            break;
        }
        resume_header |= line.trim().eq_ignore_ascii_case("session-resumed: true");
    }
    assert!(resume_header);

    let ready = text_frame(&mut socket).await;
    assert_eq!(ready["op"], "ready");
    assert_eq!(ready["resumed"], true);
    assert_eq!(ready["sessionId"], SESSION);

    assert_eq!(text_frame(&mut socket).await["type"], "fixture");
    let update = tokio::time::timeout(Duration::from_millis(500), async {
        for _ in 0..2 {
            let frame = text_frame(&mut socket).await;
            if frame["op"] == "playerUpdate" {
                return Some(frame);
            }
        }
        None
    })
    .await;
    server.abort();
    let player = update.expect("resume omitted the retained player snapshot").unwrap();
    assert_eq!(player["guildId"], "1");
}

struct RejectSwitch(tokio::io::DuplexStream, Option<tokio::sync::oneshot::Sender<()>>);

impl tokio::io::AsyncRead for RejectSwitch {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

impl tokio::io::AsyncWrite for RejectSwitch {
    fn poll_write(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        bytes: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        assert!(bytes.starts_with(b"HTTP/1.1 101"), "handler did not accept the upgrade");
        self.1.take().unwrap().send(()).unwrap();
        std::task::Poll::Ready(Err(std::io::ErrorKind::BrokenPipe.into()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

struct SingleConnection(Option<RejectSwitch>);

impl axum::serve::Listener for SingleConnection {
    type Io = RejectSwitch;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match self.0.take() {
            Some(io) => (io, self.local_addr().unwrap()),
            None => std::future::pending().await,
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        Ok(SocketAddr::from(([127, 0, 0, 1], 80)))
    }
}

async fn fail_upgrade(state: AppState, session_header: &str) {
    let (mut client, transport) = tokio::io::duplex(1024);
    let (attempted, switched) = tokio::sync::oneshot::channel();
    let listener = SingleConnection(Some(RejectSwitch(transport, Some(attempted))));
    let addr = SocketAddr::from(([127, 0, 0, 1], 80));
    let app = crate::server::router(state).layer(axum::Extension(ConnectInfo(addr)));
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let request = format!(
        "GET /v4/websocket HTTP/1.1\r\nHost: localhost\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
         Sec-WebSocket-Key: AAECAwQFBgcICQoLDA0ODw==\r\nSec-WebSocket-Version: 13\r\n\
         User-Id: 1\r\n{session_header}\r\n"
    );
    client.write_all(request.as_bytes()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(1), switched).await.unwrap().unwrap();
    assert_eq!(client.read_u8().await.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
    server.abort();
}

async fn expect_sessions(state: &AppState, counts: (usize, usize)) {
    let done = tokio::time::timeout(Duration::from_millis(300), async {
        while state.sessions.session_counts() != counts {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    assert_eq!(state.sessions.session_counts(), counts, "{done:?}");
}

#[tokio::test]
async fn failed_upgrade_releases_the_new_session() {
    let mut state = AppState::from_config(&Config::default()).await.unwrap();
    state.password = None;
    fail_upgrade(state.clone(), "").await;
    expect_sessions(&state, (0, 0)).await;
    assert_eq!(state.metrics.ws_connections[0].load(std::sync::atomic::Ordering::Relaxed), 0);
}

#[tokio::test]
async fn failed_resume_restores_the_paused_session() {
    let mut state = AppState::from_config(&Config::default()).await.unwrap();
    state.password = None;
    assert!(state.sessions.reserve_for(SESSION, 1));
    assert_eq!(state.sessions.set_resume(SESSION, Some(true), Some(1)), Some((true, 1)));
    let paused_at = Instant::now();
    assert!(state.sessions.close_or_pause(SESSION, Vec::new()).is_none());
    tokio::time::sleep(Duration::from_millis(450)).await;
    fail_upgrade(state.clone(), "Session-Id: resume-fixture\r\n").await;
    expect_sessions(&state, (0, 1)).await;
    assert_eq!(state.metrics.ws_connections[1].load(std::sync::atomic::Ordering::Relaxed), 0);
    tokio::time::sleep_until(paused_at + Duration::from_millis(1050)).await;
    expect_sessions(&state, (0, 0)).await;
}
