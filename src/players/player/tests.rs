use super::*;
use crate::{config::Config, server::AppState};
use songbird::driver::retry::{Retry, Strategy};

async fn voice_player() -> Arc<GuildPlayer> {
    let state = AppState::from_config(&Config::defaults()).await.unwrap();
    let runtime = PlayerRuntime {
        sources: state.sources,
        codecs: state.codecs,
        sessions: state.sessions,
        metrics: state.metrics,
        scheduler: state.scheduler,
        session_id: "voice-state-fixture".into(),
        bitrate: state.opus_bitrate,
        voice_policy: state.voice_policy,
        connect_timeout: state.voice_connect_timeout,
        default_crossfade: state.default_crossfade,
        frame_buffer_duration: state.frame_buffer_duration,
        start: state.start,
        stuck_threshold: state.stuck_threshold,
    };
    let player = GuildPlayer::new(GuildId::parse("1").unwrap(), runtime);
    player.with_driver(|driver| {
        driver.set_config(driver.config().clone().driver_retry(Retry {
            retry_limit: std::num::NonZeroU8::new(1),
            strategy: Strategy::Every(Duration::ZERO.into()),
        }));
    });

    player
}

#[tokio::test]
async fn voice_gateway_policy_rejects_before_dialing() {
    let player = voice_player().await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let voice = VoiceState {
        endpoint: listener.local_addr().unwrap().to_string(),
        ..VoiceState::default()
    };
    tokio::select! {
        result = player.connect_voice(3, 1, voice) => {
            assert!(result.unwrap_err().contains("non-public address"));
        }
        accepted = listener.accept() => {
            accepted.unwrap();
            panic!("opened a connection to an unapproved voice host");
        }
    }
}

#[tokio::test]
async fn phase1_failed_voice_update_clears_retired_voice_state() {
    let player = voice_player().await;
    *locked(&player.voice) = VoiceState {
        endpoint: "previous-voice.invalid".into(),
        channel_id: Some("2".into()),
        ..VoiceState::default()
    };
    let replacement = VoiceState { endpoint: "/".into(), ..VoiceState::default() };
    let result = player.connect_voice(3, 1, replacement).await;
    assert!(result.unwrap_err().contains("endpoint URL"));
    let state = player.snapshot().await;
    assert!(!state.connected);
    assert_eq!(state.voice, VoiceState::default());
}
