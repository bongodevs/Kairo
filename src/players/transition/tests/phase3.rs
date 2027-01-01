use super::*;
use songbird::input::core::io::MediaSource;
use songbird::input::{AudioStream, AudioStreamError, Compose};
use tokio::sync::Notify;

#[tokio::test]
async fn a_full_session_queue_does_not_block_the_watchdog() {
    let (player, mut rx, first) = player_with_track().await;
    for _ in 0..rx.capacity() {
        player.send_lifecycle(String::from("queued event")).await;
    }
    assert_eq!(rx.capacity(), 0);
    player.on_track_tick(first.generation, 20, 20);
    let threshold = player.runtime.stuck_threshold;
    tokio::time::sleep(threshold + Duration::from_millis(20)).await;
    assert!(first.stuck.is_due(player.now_ms(), u64::try_from(threshold.as_millis()).unwrap()));

    let check = tokio::time::timeout(Duration::from_millis(100), player.check_stuck()).await;
    assert!(check.is_ok(), "the watchdog waited for a full session event queue");
    while rx.try_recv().is_ok() {}
    player.check_stuck().await;
    assert_event(&mut rx, "TrackStuckEvent", "first", None);
    player.check_stuck().await;
    assert_no_event(&mut rx, "the retried stuck event must be emitted once");
}

struct DelayedInput {
    started: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait::async_trait]
impl Compose for DelayedInput {
    fn create(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        Err(AudioStreamError::Unsupported)
    }

    async fn create_async(
        &mut self,
    ) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        self.started.notify_one();
        self.release.notified().await;
        Err(AudioStreamError::Unsupported)
    }

    fn should_create_async(&self) -> bool {
        true
    }
}

#[tokio::test]
async fn a_pending_seek_does_not_count_as_a_playback_stall() {
    let (player, mut rx, first) = player_with_track().await;
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let input = Input::Lazy(Box::new(DelayedInput {
        started: Arc::clone(&started),
        release: Arc::clone(&release),
    }));
    let handle = player.with_driver(|driver| driver.play_only(SbTrack::from(input).pause()));
    locked(&player.current).as_mut().unwrap().handle = handle.clone();
    player.on_track_tick(first.generation, 20, 20);

    let seek = player.seek(900);
    tokio::pin!(seek);
    tokio::select! {
        _ = &mut seek => panic!("seek completed before the source was released"),
        started = tokio::time::timeout(Duration::from_secs(1), started.notified()) => started.unwrap(),
    }

    tokio::time::sleep(player.runtime.stuck_threshold + Duration::from_millis(20)).await;
    player.check_stuck().await;
    assert_no_event(&mut rx, "a pending seek emitted TrackStuckEvent");

    release.notify_one();
    handle.stop().unwrap();
    assert!(tokio::time::timeout(Duration::from_secs(1), seek).await.unwrap().is_err());
    player.check_stuck().await;
    assert_no_event(&mut rx, "the watchdog must start a fresh interval after a seek ends");
    tokio::time::sleep(player.runtime.stuck_threshold + Duration::from_millis(20)).await;
    player.check_stuck().await;
    assert_event(&mut rx, "TrackStuckEvent", "first", None);
}
