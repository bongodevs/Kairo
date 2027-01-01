use super::*;
use crate::players::events::{TrackEndHandler, TrackErrorHandler};
use songbird::events::{EventContext, EventHandler};
use songbird::input::core::errors::Error;
use songbird::tracks::{PlayError, PlayMode, TrackState};

#[tokio::test]
async fn failed_playback_emits_one_exception_then_one_load_failed_end() {
    let (player, mut rx, current) = player_with_track().await;
    let state = TrackState {
        playing: PlayMode::Errored(PlayError::Decode(Arc::new(Error::IoError(
            std::io::ErrorKind::TimedOut.into(),
        )))),
        ..TrackState::default()
    };
    let tracks = [(&state, &current.handle)];
    let ctx = EventContext::Track(&tracks);
    let error = TrackErrorHandler {
        player: Arc::downgrade(&player),
        track: current.track.make_clone(),
        end_reason: Arc::clone(&current.end_reason),
    };
    let end = TrackEndHandler {
        player: Arc::downgrade(&player),
        generation: current.generation,
        track: current.track,
        end_reason: current.end_reason,
        end_emitted: current.end_emitted,
    };

    error.act(&ctx).await;
    end.act(&ctx).await;
    end.act(&ctx).await;
    let event = next_event(&mut rx);
    assert_eq!(event["type"], "TrackExceptionEvent");
    assert_eq!(event["track"]["info"]["identifier"], "first");
    assert!(event["exception"]["causeStackTrace"].is_string());
    assert_event(&mut rx, "TrackEndEvent", "first", Some("loadFailed"));
    assert_no_event(&mut rx, "duplicate terminal event");
}
