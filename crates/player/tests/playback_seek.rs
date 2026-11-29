use super::test_support::{OpusPlayer, next_frame};
use super::*;
use crate::audio::MAX_PACKET_BYTES;
use crate::buffer::{BufferRead, FrameBufferConfig};
use crate::decode::Millis;
use crate::source::Sources;
#[tokio::test]
async fn seek_without_a_track_is_a_clean_noop() {
    let (player, _frames, _events, guard) =
        spawn_player(Sources::new(), PlayerConfig::default()).expect("spawn player");
    assert!(!player.seek(Millis::new(500)).await.expect("idle seek"));
    guard.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn disabled_seek_ghosting_clears_old_audio_immediately() {
    let config = PlayerConfig {
        frame_buffer: FrameBufferConfig::new(200).expect("buffer config"),
        use_seek_ghosting: false,
        ..PlayerConfig::default()
    };
    let mut fixture = OpusPlayer::with_config("no-seek-ghost", 160, config).await;
    fixture.player.play(fixture.track.clone(), false).await.expect("play");
    let _ = next_frame(&mut fixture.frames).await;
    while fixture.frames.len() < config.frame_buffer.capacity() {
        tokio::task::yield_now().await;
    }
    assert!(fixture.player.seek(Millis::new(2_000)).await.expect("seek"));
    // the worker clears the queue before seek returns, but the replacement can already be
    // queued, so the first frame served is the signal, not an empty read
    let (replacement, _) = next_frame(&mut fixture.frames).await;
    assert!(replacement.position >= Millis::new(2_000));
    fixture.player.stop().await.expect("stop");
    fixture.shutdown().await;
}

#[tokio::test]
async fn seeking_past_end_time_finishes_like_a_reached_marker() {
    let mut fixture = OpusPlayer::new("end-marker-seek", 160).await;
    fixture.player.set_end_time(Some(Millis::new(1_000))).await.expect("end time");
    fixture.player.play(fixture.track.clone(), false).await.expect("play");
    assert!(matches!(fixture.events.recv().await, Some(PlayerEvent::TrackStart { .. })));
    assert!(fixture.player.seek(Millis::new(2_000)).await.expect("seek"));
    let mut output = [0; MAX_PACKET_BYTES];
    loop {
        match fixture.frames.read(&mut output).expect("read") {
            BufferRead::End => break,
            BufferRead::Frame(_) | BufferRead::Empty => tokio::task::yield_now().await,
            BufferRead::Closed => panic!("closed before end marker"),
        }
    }
    assert!(matches!(
        fixture.events.recv().await,
        Some(PlayerEvent::TrackEnd { reason: TrackEndReason::Finished, .. })
    ));
    fixture.shutdown().await;
}

#[tokio::test]
async fn seek_on_unseekable_draining_track_does_not_queue_duplicate_end_sentinel() {
    use std::io::Cursor;
    use std::time::Duration;

    use crate::audio::MAX_PACKET_BYTES;
    use crate::buffer::{BufferRead, FrameBufferConfig};
    use crate::decode::Millis;
    use crate::source::{
        LoadFuture, OpenFuture, OpenedSource, Source, SourceError, SourceHints, SourceReference,
        SourceResult, Sources, TrackSource,
    };
    use crate::track::{SourceData, Track, TrackInfo};

    struct UnseekableWav(Vec<u8>);

    impl Source for UnseekableWav {
        fn name(&self) -> &str {
            "mem"
        }

        fn load<'a>(&'a self, reference: &'a SourceReference) -> LoadFuture<'a> {
            let reference = reference.clone();
            let wav = self.0.clone();
            Box::pin(async move {
                let hints = SourceHints {
                    mime_type: Some(String::from("audio/wav")),
                    file_extension: Some(String::from("wav")),
                };
                Ok(SourceResult::Opened(OpenedSource::read_only(
                    "mem",
                    reference,
                    hints,
                    Some(wav.len() as u64),
                    Cursor::new(wav),
                )))
            })
        }
    }

    impl TrackSource for UnseekableWav {
        fn open<'a>(&'a self, track: &'a Track) -> OpenFuture<'a> {
            Box::pin(async move {
                match self.load(track.reference()).await? {
                    SourceResult::Opened(opened) => Ok(Some(opened)),
                    SourceResult::NotMine | SourceResult::Empty => Ok(None),
                    _ => Err(SourceError::InvalidPlaybackResult { name: String::from("mem") }),
                }
            })
        }
    }

    let wav = crate::test_wav::pcm_wave(48_000, 2, 960 * 4);
    let mut sources = Sources::new();
    sources.register(UnseekableWav(wav)).expect("register");
    let config = PlayerConfig {
        frame_buffer: FrameBufferConfig::new(200).expect("buffer config"),
        ..PlayerConfig::default()
    };
    let (player, mut frames, mut events, guard) = spawn_player(sources, config).expect("spawn");
    let track = Track::from_parts(
        SourceReference::new("stream.wav"),
        TrackInfo {
            identifier: String::from("stream.wav"),
            is_seekable: false,
            author: String::from("Artist"),
            length: Some(Millis::new(80)),
            is_stream: false,
            title: String::from("Stream"),
            uri: Some(String::from("stream.wav")),
            source_name: String::from("mem"),
            artwork_url: None,
            isrc: None,
        },
        SourceData::probe("wav", None),
        Millis::default(),
    );

    assert!(player.play(track, false).await.expect("play"));
    assert!(matches!(events.recv().await, Some(PlayerEvent::TrackStart { .. })));

    let mut buf = [0u8; MAX_PACKET_BYTES];
    let mut frame_count = 0;
    while frame_count < 4 {
        match frames.read(&mut buf).expect("read") {
            BufferRead::Frame(_) => frame_count += 1,
            BufferRead::Empty => tokio::time::sleep(Duration::from_millis(5)).await,
            other => panic!("unexpected buffer read before 4 frames: {other:?}"),
        }
    }

    // Let the decoder finish EOF and enter Playback::Draining with the End sentinel queued.
    tokio::time::sleep(Duration::from_millis(40)).await;

    // Seeking an unseekable track fails (false), yet re-launches the worker in draining state.
    let seeked = player.seek(Millis::new(20)).await.expect("seek");
    assert!(!seeked);

    tokio::time::sleep(Duration::from_millis(40)).await;

    let mut ends = 0;
    for _ in 0..8 {
        match frames.read(&mut buf).expect("read") {
            BufferRead::End => ends += 1,
            BufferRead::Frame(_) => {}
            BufferRead::Empty => tokio::time::sleep(Duration::from_millis(5)).await,
            BufferRead::Closed => break,
        }
    }
    assert_eq!(ends, 1, "only one End sentinel should be queued; got {ends}");
    guard.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn non_ghosted_seek_while_paused_reports_seek_target_instead_of_initial_position() {
    let mut config = PlayerConfig::default();
    config.use_seek_ghosting = false;
    let fixture = OpusPlayer::with_config("non-ghosted-seek-pos", 40, config).await;
    fixture.player.play(fixture.track.clone(), false).await.expect("play");
    fixture.player.set_paused(true).await.expect("pause");
    assert!(fixture.player.seek(Millis::new(200)).await.expect("seek"));

    let state = fixture.player.state().await.expect("state");
    assert_eq!(
        state.position,
        Millis::new(200),
        "non-ghosted seek while paused must report seek target, not track.initial_position()"
    );

    fixture.player.stop().await.expect("stop");
    fixture.shutdown().await;
}
