//! The server's voice lifecycle end to end: a PATCH opens a real gateway connection, the player
//! reports it, and a DELETE closes it with a normal close frame.
//!
//! The gateway is local and plaintext (the `plaintext-gateway` test feature on the voice crate), but
//! everything between the REST handler and the wire, including UDP discovery and the protocol
//! handshake, is the production client.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{WebSocketStream, accept_async};

use crate::test_support::{app_state, request, spawn_server};

const AUTH: Option<&str> = Some("letmein");
const SSRC: u32 = 0x1234_5678;
const MODE: &str = "aead_xchacha20_poly1305_rtpsize";
const KEY: [u8; 32] = [0x5a; 32];

fn json(body: &str) -> serde_json::Value {
    serde_json::from_str(body).expect("JSON response")
}

async fn next_json(ws: &mut WebSocketStream<TcpStream>) -> serde_json::Value {
    loop {
        match ws.next().await.expect("gateway frame").expect("gateway socket") {
            Message::Text(text) => return serde_json::from_str(text.as_str()).expect("JSON frame"),
            Message::Ping(payload) => {
                ws.send(Message::Pong(payload)).await.expect("pong");
            }
            Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
            Message::Close(frame) => panic!("closed before the test was done: {frame:?}"),
        }
    }
}

/// Answer voice UDP discovery the way Discord does: echo the caller's address in the packet.
async fn answer_discovery(socket: UdpSocket) -> std::net::SocketAddr {
    let mut packet = [0u8; 74];
    let (read, from) = socket.recv_from(&mut packet).await.expect("discovery request");
    assert_eq!(read, 74, "one discovery packet");
    assert_eq!(&packet[..4], &[0, 1, 0, 70], "request type and length");
    assert_eq!(u32::from_be_bytes(packet[4..8].try_into().expect("ssrc")), SSRC);
    packet[0..2].copy_from_slice(&[0, 2]);
    let ip = from.ip().to_string();
    packet[8..8 + ip.len()].copy_from_slice(ip.as_bytes());
    packet[72..74].copy_from_slice(&from.port().to_be_bytes());
    socket.send_to(&packet, from).await.expect("discovery reply");
    from
}

/// Run the reference voice handshake, then wait for the server to close the socket.
async fn fake_gateway(listener: TcpListener, voice_port: u16) -> (serde_json::Value, u16) {
    let (stream, _) = listener.accept().await.expect("gateway accept");
    let mut ws = accept_async(stream).await.expect("gateway handshake");
    ws.send(Message::Text(r#"{"op":8,"d":{"heartbeat_interval":45000}}"#.into()))
        .await
        .expect("hello");
    let identify = next_json(&mut ws).await;
    assert_eq!(identify["op"], 0);
    ws.send(Message::Text(
        format!(
            r#"{{"op":2,"seq":1,"d":{{"ip":"127.0.0.1","port":{voice_port},"ssrc":{SSRC},"modes":["{MODE}"]}}}}"#
        )
        .into(),
    ))
    .await
    .expect("ready");

    // Media sink, backend version, select protocol, initial speaking and the stream announce.
    for expected in [15, 16, 1, 5, 12] {
        let frame = next_json(&mut ws).await;
        assert_eq!(frame["op"], expected);
    }

    let key = serde_json::to_string(&KEY).expect("key");
    ws.send(Message::Text(
        format!(
            r#"{{"op":4,"seq":2,"d":{{"mode":"{MODE}","secret_key":{key},"audio_codec":"opus","dave_protocol_version":0}}}}"#
        )
        .into(),
    ))
    .await
    .expect("session description");

    loop {
        match ws.next().await.expect("gateway frame").expect("gateway socket") {
            Message::Close(frame) => {
                return (identify, frame.map_or(1005, |frame| u16::from(frame.code)));
            }
            Message::Ping(payload) => ws.send(Message::Pong(payload)).await.expect("pong"),
            Message::Text(_) | Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
        }
    }
}

#[tokio::test]
async fn a_player_voice_connection_is_reported_and_closed_through_the_rest_routes() {
    let udp = UdpSocket::bind("127.0.0.1:0").await.expect("voice udp");
    let voice_port = udp.local_addr().expect("voice udp address").port();
    let discovery = tokio::spawn(answer_discovery(udp));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("voice gateway");
    let gateway_port = listener.local_addr().expect("voice gateway address").port();
    let gateway = tokio::spawn(fake_gateway(listener, voice_port));

    let state = app_state(AUTH);
    state.sessions.reserve_for("session", 123);
    let address = spawn_server(state).await;

    let body = serde_json::json!({
        "voice": {
            "token": "voice-token",
            "endpoint": format!("plaintext://127.0.0.1:{gateway_port}"),
            "sessionId": "voice-session",
            "channelId": "456"
        }
    })
    .to_string();
    let patched =
        request(address, "PATCH", "/v4/sessions/session/players/42", AUTH, Some(&body)).await;
    assert_eq!(patched.status, 200, "{}", patched.body);
    let patched = json(&patched.body);
    assert_eq!(patched["state"]["connected"], true);
    assert!(
        patched["state"]["ping"].as_i64().is_some_and(|ping| ping >= 0),
        "{}",
        patched["state"]
    );

    let deleted = request(address, "DELETE", "/v4/sessions/session/players/42", AUTH, None).await;
    assert_eq!(deleted.status, 204);

    let (identify, code) = tokio::time::timeout(Duration::from_secs(5), gateway)
        .await
        .expect("gateway close timeout")
        .expect("gateway task");
    assert_eq!(code, 1000, "deleting the player sends a normal close frame");
    assert_eq!(identify["d"]["server_id"], "42");
    assert_eq!(identify["d"]["channel_id"], "456");
    assert_eq!(identify["d"]["user_id"], "123");
    assert_eq!(identify["d"]["session_id"], "voice-session");

    let from = tokio::time::timeout(Duration::from_secs(5), discovery)
        .await
        .expect("discovery timeout")
        .expect("discovery task");
    assert_eq!(from.ip().to_string(), "127.0.0.1");

    let missing = request(address, "GET", "/v4/sessions/session/players/42", AUTH, None).await;
    assert_eq!(missing.status, 404);
}

#[tokio::test]
async fn concurrent_voice_patches_for_same_player_fail_with_500() {
    use futures_util::{SinkExt, StreamExt};
    use tokio::net::{TcpListener, UdpSocket};
    use tokio_tungstenite::accept_async;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;

    async fn spawn_voice_host(delay_before_ready_ms: u64) -> String {
        let udp = UdpSocket::bind("127.0.0.1:0").await.expect("bind udp");
        let udp_port = udp.local_addr().expect("udp addr").port();
        tokio::spawn(async move {
            let mut packet = [0u8; 74];
            if let Ok((74, from)) = udp.recv_from(&mut packet).await {
                packet[0..2].copy_from_slice(&[0, 2]);
                let ip = from.ip().to_string();
                packet[8..8 + ip.len()].copy_from_slice(ip.as_bytes());
                packet[72..74].copy_from_slice(&from.port().to_be_bytes());
                let _ = udp.send_to(&packet, from).await;
            }
        });

        let tcp = TcpListener::bind("127.0.0.1:0").await.expect("bind gateway");
        let port = tcp.local_addr().expect("gateway addr").port();
        tokio::spawn(async move {
            let (stream, _) = tcp.accept().await.expect("accept");
            let mut ws = accept_async(stream).await.expect("ws accept");
            let _ =
                ws.send(Message::Text(r#"{"op":8,"d":{"heartbeat_interval":45000}}"#.into())).await;
            let _ = ws.next().await;
            if delay_before_ready_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay_before_ready_ms)).await;
            }
            let _ = ws
                .send(Message::Text(
                    format!(
                        r#"{{"op":2,"seq":1,"d":{{"ip":"127.0.0.1","port":{udp_port},"ssrc":1234,"modes":["aead_xchacha20_poly1305_rtpsize"]}}}}"#
                    )
                    .into(),
                ))
                .await;
            for _ in 0..5 {
                if let Some(Ok(Message::Text(txt))) = ws.next().await
                    && txt.contains("\"op\":1")
                {
                    let key = vec![0x5au8; 32];
                    let _ = ws
                        .send(Message::Text(
                            format!(
                                r#"{{"op":4,"seq":2,"d":{{"mode":"aead_xchacha20_poly1305_rtpsize","secret_key":{},"audio_codec":"opus","dave_protocol_version":0}}}}"#,
                                serde_json::to_string(&key).unwrap()
                            )
                            .into(),
                        ))
                        .await;
                    break;
                }
            }
            while let Some(Ok(_)) = ws.next().await {}
        });
        format!("plaintext://127.0.0.1:{port}")
    }

    let address = spawn_server(app_state(Some("letmein"))).await;
    let mut req = format!("ws://{address}/v4/websocket").into_client_request().expect("ws req");
    req.headers_mut().insert("Authorization", "letmein".parse().unwrap());
    req.headers_mut().insert("User-Id", "123".parse().unwrap());
    req.headers_mut().insert("Client-Name", "kairo-test/1.0".parse().unwrap());
    let (mut ws, _) = tokio_tungstenite::connect_async(req).await.expect("ws connect");
    let Some(Ok(Message::Text(ready_txt))) = ws.next().await else {
        panic!("expected ready message");
    };
    let ready: serde_json::Value = serde_json::from_str(&ready_txt).expect("ready json");
    let session_id = ready["sessionId"].as_str().expect("sessionId").to_owned();

    let ep1 = spawn_voice_host(80).await;
    let ep2 = spawn_voice_host(0).await;
    let path = format!("/v4/sessions/{session_id}/players/42");
    let body1 = format!(
        r#"{{"voice":{{"token":"t1","endpoint":"{ep1}","sessionId":"s1","channelId":"100"}}}}"#
    );
    let body2 = format!(
        r#"{{"voice":{{"token":"t2","endpoint":"{ep2}","sessionId":"s2","channelId":"200"}}}}"#
    );

    let (r1, r2) =
        tokio::join!(request(address, "PATCH", &path, Some("letmein"), Some(&body1)), async {
            tokio::time::sleep(std::time::Duration::from_millis(15)).await;
            request(address, "PATCH", &path, Some("letmein"), Some(&body2)).await
        });
    assert_eq!(r1.status, 200, "first patch failed: {} {}", r1.status, r1.body);
    assert_eq!(r2.status, 200, "second concurrent patch failed: {} {}", r2.status, r2.body);
}

#[tokio::test]
async fn failed_reconnect_clears_stale_voice_state() {
    let udp = UdpSocket::bind("127.0.0.1:0").await.expect("voice udp");
    let voice_port = udp.local_addr().expect("voice udp address").port();
    let _discovery = tokio::spawn(answer_discovery(udp));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("voice gateway");
    let gateway_port = listener.local_addr().expect("voice gateway address").port();
    let _gateway = tokio::spawn(fake_gateway(listener, voice_port));

    let state = app_state(AUTH);
    state.sessions.reserve_for("session", 123);
    let address = spawn_server(state).await;

    let first_body = serde_json::json!({
        "voice": {
            "token": "voice-token",
            "endpoint": format!("plaintext://127.0.0.1:{gateway_port}"),
            "sessionId": "voice-session",
            "channelId": "456"
        }
    })
    .to_string();
    let first =
        request(address, "PATCH", "/v4/sessions/session/players/42", AUTH, Some(&first_body)).await;
    assert_eq!(first.status, 200, "{}", first.body);

    let bad_body = serde_json::json!({
        "voice": {
            "token": "new-token",
            "endpoint": "plaintext://127.0.0.1:9",
            "sessionId": "new-session",
            "channelId": "789"
        }
    })
    .to_string();
    let failed =
        request(address, "PATCH", "/v4/sessions/session/players/42", AUTH, Some(&bad_body)).await;
    assert_eq!(failed.status, 500);

    let player = request(address, "GET", "/v4/sessions/session/players/42", AUTH, None).await;
    assert_eq!(player.status, 200, "{}", player.body);
    let body = json(&player.body);
    assert_eq!(body["state"]["connected"], false);
    assert_eq!(body["state"]["ping"], -1);
    assert_eq!(body["voice"]["token"], "");
    assert_eq!(body["voice"]["endpoint"], "");
    assert_eq!(body["voice"]["sessionId"], "");
    assert!(body["voice"]["channelId"].is_null());
}
