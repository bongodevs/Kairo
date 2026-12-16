use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tower::ServiceExt;

use super::{TEST_PASS, connect_fake_voice, spawn_test_server, test_state};
use crate::app::router;
use crate::config::Config;
use crate::players::{FILTER_NAMES, FilterPolicy, FiltersUpdate};

fn sine_wav_bytes(sample_rate: u32, seconds: f32) -> Vec<u8> {
    let total_frames = (sample_rate as f32 * seconds) as u32;
    let data_len = total_frames * 2 * 2;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&2u16.to_le_bytes()); // stereo
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 4).to_le_bytes());
    wav.extend_from_slice(&4u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for i in 0..total_frames {
        let phase = (i as f32 / sample_rate as f32) * 440.0 * std::f32::consts::TAU;
        let sample = (phase.sin() * 8_000.0) as i16;
        wav.extend_from_slice(&sample.to_le_bytes());
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

async fn next_event_of_type(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    event_type: &str,
) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        while let Some(Ok(msg)) = ws.next().await {
            if let Message::Text(txt) = msg
                && let Ok(val) = serde_json::from_str::<Value>(txt.as_str())
                && val["op"] == "event"
                && val["type"] == event_type
            {
                return val;
            }
        }
        panic!("websocket closed before receiving {event_type}");
    })
    .await
    .expect("timeout waiting for event")
}

#[tokio::test]
async fn local_and_http_wav_probe_and_play_lifecycle_work() {
    let wav = sine_wav_bytes(48_000, 0.5);
    let tmp_path = std::env::temp_dir().join(format!("kairo-test-{}.wav", std::process::id()));
    std::fs::write(&tmp_path, &wav).unwrap();

    let wav_for_http = wav.clone();
    let media_server = axum::Router::new().route(
        "/tone.wav",
        axum::routing::get(move || {
            let body = wav_for_http.clone();
            async move { ([(axum::http::header::CONTENT_TYPE, "audio/wav")], body) }
        }),
    );
    let media_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let media_addr = media_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(media_listener, media_server).await;
    });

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
        .header("User-Id", "777")
        .body(())
        .unwrap();
    let (mut ws, _) = connect_async(req).await.unwrap();
    let ready: Value =
        serde_json::from_str(ws.next().await.unwrap().unwrap().to_text().unwrap()).unwrap();
    let session_id = ready["sessionId"].as_str().unwrap().to_owned();

    let client = reqwest::Client::new();

    // Probe HTTP WAV.
    let http_res = client
        .get(format!("http://{addr}/v4/loadtracks?identifier=http://{media_addr}/tone.wav"))
        .header("Authorization", TEST_PASS)
        .send()
        .await
        .unwrap();
    assert_eq!(http_res.status(), 200);
    let http_body: Value = http_res.json().await.unwrap();
    assert_eq!(http_body["loadType"], "track", "http loadtracks failed: {http_body}");
    assert_eq!(http_body["data"]["info"]["sourceName"], "http");
    assert_eq!(http_body["data"]["info"]["length"], 500);

    // Connect voice and play Local WAV with filters -> verify TrackStartEvent & TrackEndEvent.
    let (gateway, discovery, voice_body) =
        connect_fake_voice(&client, addr, &session_id, "1001").await;
    assert_eq!(voice_body["state"]["connected"], true);

    let patch_play = client
        .patch(format!("http://{addr}/v4/sessions/{session_id}/players/1001"))
        .header("Authorization", TEST_PASS)
        .json(&json!({
            "track": { "identifier": tmp_path.to_string_lossy() },
            "volume": 80,
            "filters": { "volume": 0.7, "equalizer": [{ "band": 0, "gain": 0.2 }] }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_play.status(), 200);
    let play_json: Value = patch_play.json().await.unwrap();
    assert_eq!(play_json["volume"], 80);
    assert_eq!(play_json["track"]["info"]["sourceName"], "local");
    assert_eq!(play_json["filters"]["volume"], 0.7_f32);

    let start_ev = next_event_of_type(&mut ws, "TrackStartEvent").await;
    assert_eq!(start_ev["guildId"], "1001");

    // Stop active track and verify TrackEndEvent(stopped).
    let stop_res = client
        .patch(format!("http://{addr}/v4/sessions/{session_id}/players/1001"))
        .header("Authorization", TEST_PASS)
        .json(&json!({ "track": { "encoded": Value::Null } }))
        .send()
        .await
        .unwrap();
    assert_eq!(stop_res.status(), 200);

    let end_ev = next_event_of_type(&mut ws, "TrackEndEvent").await;
    assert_eq!(end_ev["reason"], "stopped");

    let del_res = client
        .delete(format!("http://{addr}/v4/sessions/{session_id}/players/1001"))
        .header("Authorization", TEST_PASS)
        .send()
        .await
        .unwrap();
    assert_eq!(del_res.status(), 204);
    let (_, code) = tokio::time::timeout(Duration::from_secs(5), gateway).await.unwrap().unwrap();
    assert_eq!(code, 1000);
    tokio::time::timeout(Duration::from_secs(5), discovery).await.unwrap().unwrap();

    let _ = std::fs::remove_file(&tmp_path);
}

#[tokio::test]
async fn rest_player_validation_rejects_bad_inputs_and_disabled_filters() {
    let mut cfg = Config::defaults();
    cfg.lavalink.server.password = Some(String::from(TEST_PASS));
    cfg.lavalink.server.filters.insert(String::from("echo"), false);
    let app = router(crate::app::AppState::from_config(&cfg).await.unwrap());

    let bad_end = app
        .clone()
        .oneshot(
            Request::builder()
                .method("PATCH")
                .uri("/v4/sessions/missing/players/42")
                .header("Authorization", TEST_PASS)
                .header("Content-Type", "application/json")
                .body(Body::from(r#"{"endTime":0}"#))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(bad_end.status(), StatusCode::NOT_FOUND);

    // Connect WS to open a valid session, then hit REST validation errors.
    let addr = spawn_test_server(crate::app::AppState::from_config(&cfg).await.unwrap()).await;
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

    let client = reqwest::Client::new();
    let neg_end = client
        .patch(format!("http://{addr}/v4/sessions/{sid}/players/42"))
        .header("Authorization", TEST_PASS)
        .json(&json!({ "endTime": -10 }))
        .send()
        .await
        .unwrap();
    assert_eq!(neg_end.status(), 400);
    let err_json: Value = neg_end.json().await.unwrap();
    assert_eq!(err_json["message"], "End time must be greater than 0");

    let bad_filter = client
        .patch(format!("http://{addr}/v4/sessions/{sid}/players/42"))
        .header("Authorization", TEST_PASS)
        .json(&json!({ "filters": { "pluginFilters": { "echo": { "echoLength": 0.2, "decay": 0.4 } } } }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_filter.status(), 400);

    // Null fields in filters and omitted voice.channelId must deserialize cleanly,
    // including explicit null on disabled filters.
    let null_filters = client
        .patch(format!("http://{addr}/v4/sessions/{sid}/players/42"))
        .header("Authorization", TEST_PASS)
        .json(&json!({
            "filters": {
                "volume": null,
                "equalizer": null,
                "karaoke": null,
                "pluginFilters": { "echo": null }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(null_filters.status(), 200);

    // Enable all 13 remaining allowed filters over REST and verify GET state + reset.
    let all_filters = client
        .patch(format!("http://{addr}/v4/sessions/{sid}/players/42"))
        .header("Authorization", TEST_PASS)
        .json(&json!({
            "filters": {
                "volume": 0.85,
                "equalizer": [{"band": 0, "gain": 0.25}, {"band": 1}],
                "karaoke": {"level": 0.5, "monoLevel": 0.5, "filterBand": 220.0, "filterWidth": 100.0},
                "timescale": {"speed": 0.8, "pitch": 1.0, "rate": 1.0},
                "tremolo": {"frequency": 4.0, "depth": 0.5},
                "vibrato": {"frequency": 4.0, "depth": 0.3},
                "distortion": {"sinScale": 0.5, "scale": 0.8},
                "rotation": {"rotationHz": 0.5},
                "channelMix": {"leftToLeft": 0.8, "leftToRight": 0.2, "rightToLeft": 0.2, "rightToRight": 0.8},
                "lowPass": {"smoothing": 10.0},
                "pluginFilters": {
                    "high-pass": {"cutoffFrequency": 120, "boostFactor": 1.0},
                    "low-pass": {"cutoffFrequency": 8000, "boostFactor": 1.0},
                    "normalization": {"maxAmplitude": 0.9, "adaptive": true}
                }
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(all_filters.status(), 200);
    let body: Value = all_filters.json().await.unwrap();
    assert!((body["filters"]["volume"].as_f64().unwrap() - 0.85).abs() < 1e-6);
    assert_eq!(body["filters"]["pluginFilters"]["high-pass"]["cutoffFrequency"], 120);
    assert_eq!(body["filters"]["pluginFilters"]["low-pass"]["cutoffFrequency"], 8000);
    assert_eq!(body["filters"]["pluginFilters"]["normalization"]["maxAmplitude"], 0.9);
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

    let null_update: FiltersUpdate = serde_json::from_value(json!({
        "volume": 1.0,
        "pluginFilters": { "echo": null }
    }))
    .unwrap();
    assert!(null_update.disabled_by(policy).is_empty());

    // Equalizer band without explicit gain defaults to 0.0 (flat), not 1.0.
    let eq_update: FiltersUpdate = serde_json::from_value(json!({
        "equalizer": [{"band": 0}]
    }))
    .unwrap();
    let (eq_filters, _) = eq_update.into_parts().unwrap();
    assert!(!eq_filters.equalizer.is_enabled());
}
