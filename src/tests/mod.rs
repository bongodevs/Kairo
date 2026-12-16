mod jiosaavn;
mod playback;

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures_util::{SinkExt, StreamExt};
use kairo_core::track::codec::{self, TrackCodecs};
use kairo_core::track::{SourceData, TrackBuilder, TrackInfo};
use kairo_core::{Millis, SourceReference};
use serde_json::{Map, Value, json};
use songbird::driver::AudioFilter;
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{WebSocketStream, accept_async, connect_async};
use tower::ServiceExt;

use crate::app::{AppState, router};
use crate::config::Config;
use crate::players::filter_chain::KairoFilterChain;
use crate::players::{FILTER_NAMES, FilterPolicy, FiltersUpdate};
use crate::sources::jiosaavn::model::JioSaavnCodec;

pub(super) const TEST_PASS: &str = "secret-pass";

pub(super) async fn app_body_json(res: axum::response::Response) -> Value {
    let bytes = axum::body::to_bytes(res.into_body(), 1024 * 64).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

pub(super) async fn test_state() -> AppState {
    let mut cfg = Config::defaults();
    cfg.lavalink.server.password = Some(String::from(TEST_PASS));
    cfg.lavalink.server.sources.local = true;
    AppState::from_config(&cfg).await.expect("test AppState")
}

pub(super) async fn spawn_test_server(state: AppState) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let app = router(state);
    tokio::spawn(async move {
        let _ =
            axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()).await;
    });
    addr
}

#[test]
fn root_config_toml_parses_and_validates() {
    let cfg = Config::load(Path::new("config.toml")).expect("config.toml must parse");
    assert_eq!(cfg.server.port, 2333);
    assert_eq!(cfg.lavalink.server.password.as_deref(), Some("youshallnotpass"));
}

#[test]
fn jiosaavn_codec_roundtrips_plugin_info_and_position() {
    let mut codecs = TrackCodecs::new();
    codecs.register(JioSaavnCodec).unwrap();
    let info = TrackInfo {
        identifier: String::from("song-1"),
        is_seekable: true,
        author: String::from("Artist"),
        length: Some(Millis::new(180_000)),
        is_stream: false,
        title: String::from("Song Title"),
        uri: Some(String::from("https://www.jiosaavn.com/song/demo/song-1")),
        source_name: String::from("jiosaavn"),
        artwork_url: None,
        isrc: None,
    };
    let mut plugin_info = Map::new();
    plugin_info.insert(String::from("isPreview"), Value::Bool(true));
    plugin_info.insert(
        String::from("previewUrl"),
        Value::String(String::from("https://media.example.test/preview.mp3")),
    );
    let track = TrackBuilder::new(SourceReference::with_title("song-1", "Song Title"), info)
        .source_data(SourceData::None)
        .plugin_info(plugin_info)
        .initial_position(Millis::new(5_000))
        .build();
    let encoded = codec::encode(&track.snapshot(Millis::new(5_000)), &codecs).unwrap();
    let decoded = match codec::decode(&encoded, &codecs).unwrap() {
        codec::DecodeTrack::Track(t) => t,
        other => panic!("unexpected decode result: {other:?}"),
    };
    assert_eq!(decoded.initial_position(), Millis::new(5_000));
    assert_eq!(decoded.plugin_info().get("isPreview"), Some(&Value::Bool(true)));
    assert_eq!(
        decoded.plugin_info().get("previewUrl"),
        Some(&Value::String(String::from("https://media.example.test/preview.mp3")))
    );
}

#[tokio::test]
async fn jiosaavn_loadtracks_and_decodetrack_work_over_rest() {
    let mock_api = axum::Router::new().route(
        "/api.php",
        axum::routing::get(|| async {
            axum::Json(json!({
                "results": [{
                    "id": "song-99",
                    "song": "Kesariya",
                    "primary_artists": "Arijit Singh",
                    "duration": 268,
                    "perma_url": "https://www.jiosaavn.com/song/kesariya/song-99",
                    "image": "https://c.saavncdn.com/150x150.jpg"
                }]
            }))
        }),
    );
    let api_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_addr = api_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(api_listener, mock_api).await;
    });

    let mut cfg = Config::defaults();
    cfg.lavalink.server.password = Some(String::from(TEST_PASS));
    cfg.sources.jiosaavn.endpoint = Some(format!("http://{api_addr}/api.php"));
    let app = router(AppState::from_config(&cfg).await.unwrap());

    let res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v4/loadtracks?identifier=jssearch%3Akesariya")
                .header("Authorization", TEST_PASS)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(res.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&axum::body::to_bytes(res.into_body(), 1024 * 64).await.unwrap())
            .unwrap();
    assert_eq!(body["loadType"], "search");
    let first = &body["data"][0];
    assert_eq!(first["info"]["sourceName"], "jiosaavn");
    assert_eq!(first["info"]["title"], "Kesariya");

    let encoded = first["encoded"].as_str().unwrap();
    let dec = app
        .oneshot(
            Request::builder()
                .uri(format!("/v4/decodetrack?encodedTrack={encoded}"))
                .header("Authorization", TEST_PASS)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(dec.status(), StatusCode::OK);
}

#[test]
fn filter_chain_covers_all_14_filters_and_timescale_via_songbird_trait() {
    let payload: FiltersUpdate = serde_json::from_value(json!({
        "volume": 0.8,
        "equalizer": [{"band": 0, "gain": 0.25}, {"band": 2, "gain": -0.15}],
        "karaoke": {"level": 0.5, "monoLevel": 0.5, "filterBand": 220.0, "filterWidth": 100.0},
        "timescale": {"speed": 1.25, "pitch": 1.0, "rate": 1.0},
        "tremolo": {"frequency": 4.0, "depth": 0.5},
        "vibrato": {"frequency": 4.0, "depth": 0.3},
        "distortion": {"sinScale": 0.5, "scale": 0.8},
        "rotation": {"rotationHz": 0.5},
        "channelMix": {"leftToLeft": 0.8, "leftToRight": 0.2, "rightToLeft": 0.2, "rightToRight": 0.8},
        "lowPass": {"smoothing": 10.0},
        "pluginFilters": {
            "high-pass": {"cutoffFrequency": 120, "boostFactor": 1.0},
            "low-pass": {"cutoffFrequency": 8000, "boostFactor": 1.0},
            "normalization": {"maxAmplitude": 0.9, "adaptive": true},
            "echo": {"echoLength": 0.1, "decay": 0.3}
        }
    }))
    .expect("valid filter JSON");
    let (filters, wire) = payload.into_parts().expect("valid filter configs");
    assert!(wire.contains_key("pluginFilters"));

    let mut chain = KairoFilterChain::new(filters).expect("KairoFilterChain");
    assert!(!chain.is_idle());

    let mut input = vec![0.0f32; 960 * 2];
    for (i, sample) in input.iter_mut().enumerate() {
        *sample = ((i / 2) as f32 / 48_000.0 * 440.0 * std::f32::consts::TAU).sin() * 0.4;
    }
    let mut output = Vec::new();
    let mut total_frames = 0;
    for _ in 0..4 {
        total_frames += chain.process(&input, &mut output, 2);
    }
    assert!(total_frames > 0);
    assert!(output.iter().all(|s| s.is_finite()));

    let idle_chain = KairoFilterChain::new(Default::default()).unwrap();
    assert!(idle_chain.is_idle());
}

#[test]
fn filter_policy_blocks_disabled_filters() {
    let mut map = std::collections::BTreeMap::new();
    map.insert(String::from("echo"), false);
    let policy = FilterPolicy::configured(&map);
    assert!(!policy.allows("echo"));
    assert_eq!(FILTER_NAMES.len(), 14);
    let update: FiltersUpdate = serde_json::from_value(json!({
        "pluginFilters": { "echo": { "echoLength": 0.2, "decay": 0.4 } }
    }))
    .unwrap();
    assert_eq!(update.disabled_by(policy), vec!["echo"]);
}

#[tokio::test]
async fn rest_auth_info_stats_and_track_codec_routes() {
    let state = test_state().await;
    let app = router(state);

    let unauth = app
        .clone()
        .oneshot(Request::builder().uri("/v4/info").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

    let info_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v4/info")
                .header("Authorization", TEST_PASS)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(info_res.status(), StatusCode::OK);
    assert_eq!(info_res.headers().get("lavalink-api-version").unwrap(), "4");
    let info_bytes = axum::body::to_bytes(info_res.into_body(), 1024 * 64).await.unwrap();
    let info_json: Value = serde_json::from_slice(&info_bytes).unwrap();
    assert_eq!(info_json["filters"].as_array().unwrap().len(), 14);
    assert_eq!(info_json["sourceManagers"], json!(["http", "local", "jiosaavn"]));
    assert_eq!(info_json["plugins"], json!([]));

    let stats_res = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/v4/stats")
                .header("Authorization", TEST_PASS)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(stats_res.status(), StatusCode::OK);
}

#[tokio::test]
async fn websocket_ready_and_session_resume() {
    let state = test_state().await;
    let addr = spawn_test_server(state).await;

    let req = tokio_tungstenite::tungstenite::http::Request::builder()
        .uri(format!("ws://{addr}/v4/websocket"))
        .header("Host", addr.to_string())
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("Authorization", TEST_PASS)
        .header("User-Id", "123456")
        .header("Client-Name", "kairo-test")
        .body(())
        .unwrap();
    let (mut ws, _) = connect_async(req).await.expect("ws connect");
    let first = ws.next().await.unwrap().unwrap();
    let ready: Value = serde_json::from_str(first.to_text().unwrap()).unwrap();
    assert_eq!(ready["op"], "ready");
    assert_eq!(ready["resumed"], false);
    let session_id = ready["sessionId"].as_str().unwrap().to_owned();

    // Enable resuming on the session via REST.
    let client = reqwest::Client::new();
    let patch_res = client
        .patch(format!("http://{addr}/v4/sessions/{session_id}"))
        .header("Authorization", TEST_PASS)
        .json(&json!({ "resuming": true, "timeout": 30 }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_res.status(), 200);

    drop(ws);
    tokio::time::sleep(Duration::from_millis(50)).await;

    let resume_req = tokio_tungstenite::tungstenite::http::Request::builder()
        .uri(format!("ws://{addr}/v4/websocket"))
        .header("Host", addr.to_string())
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("Authorization", TEST_PASS)
        .header("User-Id", "123456")
        .header("Session-Id", &session_id)
        .body(())
        .unwrap();
    let (mut resumed_ws, resp) = connect_async(resume_req).await.expect("ws resume");
    assert_eq!(resp.headers().get("session-resumed").unwrap(), "true");
    let frame = resumed_ws.next().await.unwrap().unwrap();
    let ready2: Value = serde_json::from_str(frame.to_text().unwrap()).unwrap();
    assert_eq!(ready2["op"], "ready");
    assert_eq!(ready2["resumed"], true);
    assert_eq!(ready2["sessionId"], session_id);
}

pub(super) async fn answer_discovery(socket: UdpSocket, ssrc: u32) -> UdpSocket {
    let mut packet = [0u8; 74];
    let (read, from) = socket.recv_from(&mut packet).await.unwrap();
    assert_eq!(read, 74);
    assert_eq!(u32::from_be_bytes(packet[4..8].try_into().unwrap()), ssrc);
    packet[0..2].copy_from_slice(&[0, 2]);
    let ip = from.ip().to_string();
    packet[8..8 + ip.len()].copy_from_slice(ip.as_bytes());
    packet[72..74].copy_from_slice(&from.port().to_be_bytes());
    socket.send_to(&packet, from).await.unwrap();
    socket
}

async fn next_json(ws: &mut WebSocketStream<TcpStream>) -> Value {
    loop {
        match ws.next().await.unwrap().unwrap() {
            Message::Text(txt) => return serde_json::from_str(txt.as_str()).unwrap(),
            Message::Ping(p) => ws.send(Message::Pong(p)).await.unwrap(),
            Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
            Message::Close(f) => panic!("closed early: {f:?}"),
        }
    }
}

async fn fake_songbird_gateway(listener: TcpListener, voice_port: u16) -> (Value, u16) {
    const SSRC: u32 = 0x1234_5678;
    const MODE: &str = "aead_xchacha20_poly1305_rtpsize";
    let key = [0x5au8; 32];

    let (stream, _) = listener.accept().await.unwrap();
    let mut ws = accept_async(stream).await.unwrap();
    let identify = next_json(&mut ws).await;
    assert_eq!(identify["op"], 0);

    ws.send(Message::Text(r#"{"op":8,"d":{"heartbeat_interval":45000}}"#.into())).await.unwrap();
    ws.send(Message::Text(
        format!(
            r#"{{"op":2,"d":{{"ip":"127.0.0.1","port":{voice_port},"ssrc":{SSRC},"modes":["{MODE}"]}}}}"#
        )
        .into(),
    ))
    .await
    .unwrap();

    let select = next_json(&mut ws).await;
    assert_eq!(select["op"], 1);

    let key_json = serde_json::to_string(&key).unwrap();
    ws.send(Message::Text(
        format!(
            r#"{{"op":4,"d":{{"mode":"{MODE}","secret_key":{key_json},"dave_protocol_version":0}}}}"#
        )
        .into(),
    ))
    .await
    .unwrap();

    loop {
        match ws.next().await.unwrap().unwrap() {
            Message::Close(frame) => {
                return (identify, frame.map_or(1005, |f| u16::from(f.code)));
            }
            Message::Ping(p) => ws.send(Message::Pong(p)).await.unwrap(),
            _ => {}
        }
    }
}

pub(super) async fn connect_fake_voice(
    client: &reqwest::Client,
    addr: SocketAddr,
    session_id: &str,
    guild_id: &str,
) -> (tokio::task::JoinHandle<(Value, u16)>, tokio::task::JoinHandle<UdpSocket>, Value) {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let voice_port = udp.local_addr().unwrap().port();
    let discovery = tokio::spawn(answer_discovery(udp, 0x1234_5678));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_port = listener.local_addr().unwrap().port();
    let gateway = tokio::spawn(fake_songbird_gateway(listener, voice_port));

    let patch_res = client
        .patch(format!("http://{addr}/v4/sessions/{session_id}/players/{guild_id}"))
        .header("Authorization", TEST_PASS)
        .json(&json!({
            "voice": {
                "token": "voice-token",
                "endpoint": format!("plaintext://127.0.0.1:{gw_port}"),
                "sessionId": "voice-session",
                "channelId": "456"
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_res.status(), 200);
    let body: Value = patch_res.json().await.unwrap();
    (gateway, discovery, body)
}

#[tokio::test]
async fn songbird_voice_connection_connects_and_closes_cleanly() {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let voice_port = udp.local_addr().unwrap().port();
    let discovery = tokio::spawn(answer_discovery(udp, 0x1234_5678));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gw_port = listener.local_addr().unwrap().port();
    let gateway = tokio::spawn(fake_songbird_gateway(listener, voice_port));

    let state = test_state().await;
    let addr = spawn_test_server(state).await;

    let ws_req = tokio_tungstenite::tungstenite::http::Request::builder()
        .uri(format!("ws://{addr}/v4/websocket"))
        .header("Host", addr.to_string())
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("Authorization", TEST_PASS)
        .header("User-Id", "123")
        .body(())
        .unwrap();
    let (mut ws, _) = connect_async(ws_req).await.unwrap();
    let ready: Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    let session_id = ready["sessionId"].as_str().unwrap().to_owned();

    let client = reqwest::Client::new();
    let patch_res = client
        .patch(format!("http://{addr}/v4/sessions/{session_id}/players/42"))
        .header("Authorization", TEST_PASS)
        .json(&json!({
            "voice": {
                "token": "voice-token",
                "endpoint": format!("plaintext://127.0.0.1:{gw_port}"),
                "sessionId": "voice-session",
                "channelId": "456"
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_res.status(), 200);
    let body: Value = patch_res.json().await.unwrap();
    assert_eq!(body["state"]["connected"], true);
    assert_eq!(body["voice"]["channelId"], "456");
    assert!(body["state"]["ping"].as_i64().unwrap() >= 0);

    let del_res = client
        .delete(format!("http://{addr}/v4/sessions/{session_id}/players/42"))
        .header("Authorization", TEST_PASS)
        .send()
        .await
        .unwrap();
    assert_eq!(del_res.status(), 204);

    let (identify, code) =
        tokio::time::timeout(Duration::from_secs(5), gateway).await.unwrap().unwrap();
    assert_eq!(code, 1000);
    assert_eq!(identify["d"]["server_id"], "42");
    assert_eq!(identify["d"]["session_id"], "voice-session");
    assert_eq!(identify["d"]["token"], "voice-token");
    assert_eq!(identify["d"]["user_id"], "123");
    tokio::time::timeout(Duration::from_secs(5), discovery).await.unwrap().unwrap();
}
