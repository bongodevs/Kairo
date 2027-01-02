use super::*;
use crate::config::Config;
use serde_json::json;

#[tokio::test]
async fn failed_voice_patch_only_discards_a_new_player() {
    let mut config = Config::defaults();
    // Approved origin, denied address. Exercise driver failure without a network connection.
    config.kairo.outbound.voice = serde_json::from_value(json!({
        "customGateways": [{"origin": "wss://127.0.0.1"}]
    }))
    .unwrap();
    let state = AppState::from_config(&config).await.unwrap();
    assert!(state.sessions.reserve_for("test", 1));
    let patch = |body| {
        update_player(
            State(state.clone()),
            Path(("test".into(), "2".into())),
            ApiQuery(UpdatePlayerQuery::default()),
            ApiJson(serde_json::from_value(body).unwrap()),
        )
    };
    let voice = |endpoint: &str| {
        json!({"voice": {
            "endpoint": endpoint, "token": "test", "sessionId": "test", "channelId": "3"
        }})
    };
    let denied = voice("wss://127.0.0.1/");
    assert_eq!(patch(voice("wss://eu.discord.media/path")).await.status(), StatusCode::BAD_REQUEST);
    assert_eq!(state.sessions.player_totals(), (0, 0));
    assert_eq!(patch(denied.clone()).await.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(state.sessions.player_totals(), (0, 0));
    assert_eq!(patch(json!({"volume": 45})).await.status(), StatusCode::OK);
    assert_eq!(patch(denied).await.status(), StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(state.sessions.player_totals(), (1, 0));
    state.sessions.shutdown_all().await;
}
