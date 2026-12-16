use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use kairo_filter::{KairoFilterChain, TapeController, TapeCurve, TapeOptions};
use serde_json::{Value, json};
use songbird::driver::AudioFilter;
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

use super::{TEST_PASS, connect_fake_voice, spawn_test_server, test_state};
use crate::app::AppState;
use crate::config::Config;

fn sine_wav_bytes(sample_rate: u32, seconds: f32) -> Vec<u8> {
    let total_frames = (sample_rate as f32 * seconds) as u32;
    let data_len = total_frames * 2 * 2;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..total_frames {
        let s = ((i as f32 / sample_rate as f32 * 440.0 * std::f32::consts::TAU).sin() * 12_000.0)
            as i16;
        wav.extend_from_slice(&s.to_le_bytes());
        wav.extend_from_slice(&s.to_le_bytes());
    }
    wav
}

async fn open_ws_session(
    addr: std::net::SocketAddr,
) -> (
    String,
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>,
) {
    let ws_req = tokio_tungstenite::tungstenite::http::Request::builder()
        .uri(format!("ws://{addr}/v4/websocket"))
        .header("Host", addr.to_string())
        .header("Connection", "Upgrade")
        .header("Upgrade", "websocket")
        .header("Sec-WebSocket-Version", "13")
        .header("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ==")
        .header("Authorization", TEST_PASS)
        .header("User-Id", "888")
        .body(())
        .unwrap();
    let (mut ws, _) = connect_async(ws_req).await.unwrap();
    let ready: Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    let sid = ready["sessionId"].as_str().unwrap().to_owned();
    (sid, ws)
}

async fn next_ws_event(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    event_type: &str,
) -> Value {
    tokio::time::timeout(Duration::from_secs(6), async {
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            if let Ok(v) = serde_json::from_str::<Value>(&text)
                && v["op"] == "event"
                && v["type"] == event_type
            {
                return v;
            }
        }
        panic!("ws closed waiting for {event_type}");
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for {event_type}"))
}

#[test]
fn crossfade_config_parses_defaults_and_custom_curves() {
    let cfg: Config = toml::from_str(
        r#"
[crossfade]
enable = true
durationMs = 4500
manualDurationMs = 1500
curve = "sinusoidal"
gapless = false
"#,
    )
    .unwrap();
    let opts = cfg.crossfade.to_engine().expect("crossfade enabled");
    assert_eq!(opts.duration_ms, 4_500);
    assert_eq!(opts.manual_duration_ms, 1_500);
    assert!(!opts.gapless);
    assert!((opts.curve.ease(0.5).powi(2) + opts.curve.ease_out(0.5).powi(2) - 1.0).abs() < 1e-6);

    // When durationMs is configured without manualDurationMs, manual transitions inherit durationMs.
    let synced: Config = toml::from_str(
        r#"
[crossfade]
enable = true
durationMs = 10000
"#,
    )
    .unwrap();
    let synced_opts = synced.crossfade.to_engine().expect("crossfade enabled");
    assert_eq!(synced_opts.duration_ms, 10_000);
    assert_eq!(synced_opts.manual_duration_ms, 10_000);
}

#[test]
fn filter_chain_tape_ramps_pause_and_resume() {
    let tape = Arc::new(TapeController::new());
    tape.set_options(Some(TapeOptions { duration_ms: 80, curve: TapeCurve::Linear }));
    let mut chain = KairoFilterChain::with_tape(Default::default(), Some(Arc::clone(&tape)))
        .expect("filter chain");
    assert!(chain.is_idle());

    let input = vec![0.4_f32; 960 * 2];
    let mut output = Vec::new();

    tape.begin_pause(Vec::new());
    assert!(!chain.is_idle());

    let mut emitted_frames = 0;
    for _ in 0..8 {
        let frames = chain.process(&input, &mut output, 2);
        if frames == 0 {
            break;
        }
        emitted_frames += frames;
        assert!(output.iter().all(|s| s.is_finite()));
    }
    assert!(emitted_frames > 0);
    assert_eq!(chain.process(&input, &mut output, 2), 0);

    tape.begin_resume();
    let mut resumed_frames = 0;
    for _ in 0..10 {
        resumed_frames += chain.process(&input, &mut output, 2);
    }
    assert!(resumed_frames > 0);
}

#[tokio::test]
async fn crossfade_manual_transition_and_tape_pause_work_end_to_end() {
    let audio_srv = axum::Router::new()
        .route(
            "/one.wav",
            axum::routing::get(|| async {
                ([(axum::http::header::CONTENT_TYPE, "audio/wav")], sine_wav_bytes(48_000, 1.5))
            }),
        )
        .route(
            "/two.wav",
            axum::routing::get(|| async {
                ([(axum::http::header::CONTENT_TYPE, "audio/wav")], sine_wav_bytes(48_000, 1.5))
            }),
        );
    let audio_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let audio_addr = audio_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(audio_listener, audio_srv).await;
    });

    let addr = spawn_test_server(test_state().await).await;
    let (sid, mut ws) = open_ws_session(addr).await;
    let client = reqwest::Client::new();

    // transition: true without active track or nextTrack fails cleanly.
    let err_res = client
        .patch(format!("http://{addr}/v4/sessions/{sid}/players/77"))
        .header("Authorization", TEST_PASS)
        .json(&json!({ "transition": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(err_res.status(), 400);

    let (gateway, discovery, voice_body) = connect_fake_voice(&client, addr, &sid, "77").await;
    assert_eq!(voice_body["state"]["connected"], true);

    // Start track 1 + nextTrack + crossfade + tape in one update, then trigger transition.
    let play_res = client
        .patch(format!("http://{addr}/v4/sessions/{sid}/players/77"))
        .header("Authorization", TEST_PASS)
        .json(&json!({
            "track": { "identifier": format!("http://{audio_addr}/one.wav") },
            "nextTrack": { "identifier": format!("http://{audio_addr}/two.wav") },
            "crossfade": { "enable": true, "durationMs": 400, "manualDurationMs": 80, "curve": "sCurve", "gapless": true },
            "tape": { "enable": true, "durationMs": 60, "curve": "linear" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(play_res.status(), 200);
    let play_body: Value = play_res.json().await.unwrap();
    assert!(play_body["nextTrack"]["encoded"].is_string());
    assert_eq!(play_body["crossfade"]["enable"], true);
    assert_eq!(play_body["crossfade"]["manualDurationMs"], 80);

    let start1 = next_ws_event(&mut ws, "TrackStartEvent").await;
    assert!(start1["track"]["info"]["identifier"].as_str().unwrap().contains("one.wav"));

    // Pause and resume with tape active; paused flag updates immediately.
    let pause_res = client
        .patch(format!("http://{addr}/v4/sessions/{sid}/players/77"))
        .header("Authorization", TEST_PASS)
        .json(&json!({ "paused": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(pause_res.status(), 200);
    assert_eq!(pause_res.json::<Value>().await.unwrap()["paused"], true);
    tokio::time::sleep(Duration::from_millis(90)).await;

    let resume_res = client
        .patch(format!("http://{addr}/v4/sessions/{sid}/players/77"))
        .header("Authorization", TEST_PASS)
        .json(&json!({ "paused": false }))
        .send()
        .await
        .unwrap();
    assert_eq!(resume_res.status(), 200);
    assert_eq!(resume_res.json::<Value>().await.unwrap()["paused"], false);

    // Trigger manual crossfade transition into track 2.
    let skip_res = client
        .patch(format!("http://{addr}/v4/sessions/{sid}/players/77"))
        .header("Authorization", TEST_PASS)
        .json(&json!({ "transition": true }))
        .send()
        .await
        .unwrap();
    assert_eq!(skip_res.status(), 200);

    let end1 = next_ws_event(&mut ws, "TrackEndEvent").await;
    assert_eq!(end1["reason"], "crossfade");
    let start2 = next_ws_event(&mut ws, "TrackStartEvent").await;
    assert!(start2["track"]["info"]["identifier"].as_str().unwrap().contains("two.wav"));

    let state_after: Value = client
        .get(format!("http://{addr}/v4/sessions/{sid}/players/77"))
        .header("Authorization", TEST_PASS)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(state_after["nextTrack"].is_null(), "promoted successor must clear nextTrack");

    // Resetting crossfade override with null falls back to node defaults.
    let reset_cf: Value = client
        .patch(format!("http://{addr}/v4/sessions/{sid}/players/77"))
        .header("Authorization", TEST_PASS)
        .json(&json!({ "crossfade": null }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(reset_cf["crossfade"]["enable"], false);
    assert_eq!(reset_cf["crossfade"]["gapless"], true);

    client
        .delete(format!("http://{addr}/v4/sessions/{sid}/players/77"))
        .header("Authorization", TEST_PASS)
        .send()
        .await
        .unwrap();
    let (_, code) = tokio::time::timeout(Duration::from_secs(5), gateway).await.unwrap().unwrap();
    assert_eq!(code, 1000);
    tokio::time::timeout(Duration::from_secs(5), discovery).await.unwrap().unwrap();
}

#[tokio::test]
async fn gapless_handoff_promotes_prepared_successor_on_track_end() {
    let audio_srv = axum::Router::new()
        .route(
            "/a.wav",
            axum::routing::get(|| async {
                ([(axum::http::header::CONTENT_TYPE, "audio/wav")], sine_wav_bytes(48_000, 0.25))
            }),
        )
        .route(
            "/b.wav",
            axum::routing::get(|| async {
                ([(axum::http::header::CONTENT_TYPE, "audio/wav")], sine_wav_bytes(48_000, 0.35))
            }),
        );
    let audio_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let audio_addr = audio_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(audio_listener, audio_srv).await;
    });

    let mut cfg = Config::defaults();
    cfg.lavalink.server.password = Some(String::from(TEST_PASS));
    let state = AppState::from_config(&cfg).await.unwrap();
    let addr = spawn_test_server(state).await;
    let (sid, mut ws) = open_ws_session(addr).await;
    let client = reqwest::Client::new();
    let (gateway, discovery, _) = connect_fake_voice(&client, addr, &sid, "88").await;

    let res = client
        .patch(format!("http://{addr}/v4/sessions/{sid}/players/88"))
        .header("Authorization", TEST_PASS)
        .json(&json!({
            "track": { "identifier": format!("http://{audio_addr}/a.wav") },
            "nextTrack": { "identifier": format!("http://{audio_addr}/b.wav") },
            "crossfade": { "enable": false, "gapless": true }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    let start_a = next_ws_event(&mut ws, "TrackStartEvent").await;
    assert!(start_a["track"]["info"]["identifier"].as_str().unwrap().contains("a.wav"));

    let end_a = next_ws_event(&mut ws, "TrackEndEvent").await;
    assert_eq!(end_a["reason"], "gapless");

    let start_b = next_ws_event(&mut ws, "TrackStartEvent").await;
    assert!(start_b["track"]["info"]["identifier"].as_str().unwrap().contains("b.wav"));

    let end_b = next_ws_event(&mut ws, "TrackEndEvent").await;
    assert_eq!(end_b["reason"], "finished");

    client
        .delete(format!("http://{addr}/v4/sessions/{sid}/players/88"))
        .header("Authorization", TEST_PASS)
        .send()
        .await
        .unwrap();
    let (_, code) = tokio::time::timeout(Duration::from_secs(5), gateway).await.unwrap().unwrap();
    assert_eq!(code, 1000);
    tokio::time::timeout(Duration::from_secs(5), discovery).await.unwrap().unwrap();
}
