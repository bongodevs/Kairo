use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kairo_core::track::codec::TrackCodecs;
use kairo_core::track::{TrackBuilder, TrackInfo};
use kairo_core::{Millis, SourceReference};
use kairo_filter::CrossfadeOptions;
use kairo_sources::{AudioSourcesConfig, LyricsConfig, SourceRegistry, SourcesConfig};
use serde_json::Value;
use songbird::driver::{Bitrate, Scheduler};
use songbird::input::Input;
use songbird::tracks::Track as SbTrack;
use tokio::sync::{mpsc, watch};

use super::*;
use crate::players::GuildId;
use crate::players::settings::PlayerRuntime;
use crate::server::session::{SessionSink, SessionStore, UpdateQueue};
use crate::telemetry::metrics::AppMetrics;
mod phase2;
mod phase3;
mod phase5;

fn make_track(id: &str) -> Track {
    TrackBuilder::new(
        SourceReference::new(id),
        TrackInfo {
            identifier: id.into(),
            is_seekable: true,
            author: "a".into(),
            length: Some(Millis::new(60_000)),
            is_stream: false,
            title: id.into(),
            uri: Some(format!("http://localhost/{id}.mp3")),
            artwork_url: None,
            isrc: None,
            source_name: "http".into(),
        },
    )
    .source_data(kairo_core::track::SourceData::Probe {
        name: String::from("mp3"),
        parameters: None,
    })
    .build()
}

async fn test_player(sources: &SourcesConfig) -> (Arc<GuildPlayer>, mpsc::Receiver<String>) {
    player_with_sources(
        SourceRegistry::new(
            &AudioSourcesConfig::default(),
            sources,
            &LyricsConfig::default(),
            Duration::from_secs(5),
        )
        .unwrap(),
    )
}

fn player_with_sources(sources: SourceRegistry) -> (Arc<GuildPlayer>, mpsc::Receiver<String>) {
    let sessions = Arc::new(SessionStore::new(60));
    sessions.reserve_for("s1", 1);
    let updates = Arc::new(UpdateQueue::default());
    let (msg_tx, msg_rx) = mpsc::channel(64);
    let (cancel_tx, _cancel_rx) = watch::channel(None);
    sessions.attach_sink("s1", SessionSink { messages: msg_tx, updates, cancel: cancel_tx });
    let runtime = PlayerRuntime {
        sources: Arc::new(sources),
        codecs: Arc::new(TrackCodecs::new()),
        sessions,
        metrics: Arc::new(AppMetrics::default()),
        scheduler: Scheduler::default(),
        session_id: String::from("s1"),
        bitrate: Bitrate::Bits(128_000),
        voice_policy: Arc::default(),
        connect_timeout: Duration::from_secs(5),
        default_crossfade: None,
        frame_buffer_duration: Duration::from_secs(5),
        start: Instant::now(),
        stuck_threshold: Duration::from_secs(2),
    };
    (GuildPlayer::new(GuildId::parse("1").unwrap(), runtime), msg_rx)
}

async fn player_with_track() -> (Arc<GuildPlayer>, mpsc::Receiver<String>, ActiveTrack) {
    player_with_config(&Default::default()).await
}

async fn player_with_config(
    sources: &SourcesConfig,
) -> (Arc<GuildPlayer>, mpsc::Receiver<String>, ActiveTrack) {
    let (player, rx) = test_player(sources).await;
    let handle =
        player.with_driver(|driver| driver.play_only(SbTrack::from(Input::from(Vec::<u8>::new()))));
    let active = ActiveTrack {
        generation: 1,
        track: make_track("first"),
        handle,
        end_reason: Arc::new(Mutex::new(None)),
        end_emitted: Arc::new(AtomicBool::new(false)),
        end_ms: Arc::new(Mutex::new(None)),
        last_pos_ms: Arc::new(AtomicU64::new(0)),
        stuck: Arc::new(StuckState::default()),
    };
    player.generation.store(1, Ordering::Release);
    *locked(&player.current) = Some(active.clone());
    (player, rx, active)
}

fn next_event(rx: &mut mpsc::Receiver<String>) -> Value {
    let raw = rx.try_recv().expect("expected lifecycle event");
    serde_json::from_str(&raw).expect("valid lifecycle json")
}

fn assert_event(rx: &mut mpsc::Receiver<String>, kind: &str, id: &str, reason: Option<&str>) {
    let event = next_event(rx);
    assert_eq!(event["type"], kind);
    assert_eq!(event["track"]["info"]["identifier"], id);
    if let Some(reason) = reason {
        assert_eq!(event["reason"], reason);
    }
}

fn assert_no_event(rx: &mut mpsc::Receiver<String>, context: &str) {
    assert!(rx.try_recv().is_err(), "{context}");
}

async fn signal_overlap(player: &Arc<GuildPlayer>) {
    use songbird::events::{EventContext, EventHandler};

    let generation = {
        let state = locked(&player.fade_state);
        let FadeState::Active(fade) = &*state else {
            panic!("expected active crossfade");
        };
        fade.in_generation
    };
    CrossfadeStartHandler { player: Arc::downgrade(player), generation }
        .act(&EventContext::Track(&[]))
        .await;
}

#[tokio::test]
async fn queued_track_is_prepared_before_the_fade_window() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut sources = SourcesConfig::default();
    sources
        .extra
        .insert("http".into(), serde_json::json!({"proxy": {"url": format!("http://{addr}")}}));
    let (player, mut rx, first) = player_with_config(&sources).await;
    player.set_crossfade(Some(Some(CrossfadeOptions {
        duration_ms: 5_000,
        manual_duration_ms: 300,
        curve: CrossfadeCurve::Linear,
        gapless: true,
    })));

    let uri = String::from("http://media.test/next.wav");
    let mut next = make_track("second");
    let mut info = next.info().unwrap().clone();
    info.uri = Some(uri);
    next.resolve(info, next.source_data().clone());

    // A synthetic PCM WAV makes source availability independent of external providers.
    let mut wav = b"RIFF".to_vec();
    wav.extend(96_036u32.to_le_bytes());
    wav.extend(b"WAVEfmt ");
    wav.extend(16u32.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(1u16.to_le_bytes());
    wav.extend(48_000u32.to_le_bytes());
    wav.extend(96_000u32.to_le_bytes());
    wav.extend(2u16.to_le_bytes());
    wav.extend(16u16.to_le_bytes());
    wav.extend(b"data");
    wav.extend(96_000u32.to_le_bytes());
    wav.resize(96_044, 0);
    let router = axum::Router::new().route(
        "/next.wav",
        axum::routing::get(move || async move {
            tokio::time::sleep(Duration::from_millis(600)).await;
            ([("content-type", "audio/wav")], wav)
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

    // Reproduce the old cold transition using the same source and player settings.
    let (cold, _, _) = player_with_config(&sources).await;
    cold.set_crossfade(Some(player.effective_crossfade_options()));
    *locked(&cold.next_track) = Some(next.make_clone());
    let cold_started = Instant::now();
    tokio::time::timeout(Duration::from_secs(5), cold.transition_now()).await.unwrap().unwrap();
    let cold_elapsed = cold_started.elapsed();
    assert!(cold_elapsed >= Duration::from_millis(600));
    cold.shutdown().await;

    player.set_next_track(Some(next.make_clone()));
    let slot = {
        let prepared = locked(&player.prepared_next);
        let prepared = prepared
            .as_ref()
            .expect("queueing a successor must start prefetch before the fade window");
        assert_eq!(prepared.generation, first.generation);
        Arc::clone(&prepared.slot)
    };
    assert!(
        tokio::time::timeout(Duration::from_secs(5), slot.lock())
            .await
            .unwrap()
            .as_ref()
            .is_some_and(Result::is_ok)
    );
    let started = Instant::now();
    tokio::time::timeout(Duration::from_millis(500), player.transition_now())
        .await
        .unwrap()
        .unwrap();
    eprintln!(
        "manual transition: cold {} ms, prepared {} ms",
        cold_elapsed.as_millis(),
        started.elapsed().as_millis()
    );
    signal_overlap(&player).await;
    assert_event(&mut rx, "TrackEndEvent", "first", Some("crossfade"));
    assert_event(&mut rx, "TrackStartEvent", "second", None);

    // While the fade is audible, prepare the next successor for the incoming generation.
    player.set_next_track(Some(next));
    let (generation, early_slot) = {
        let prepared = locked(&player.prepared_next);
        let prepared = prepared.as_ref().unwrap();
        assert_ne!(prepared.generation, first.generation);
        (prepared.generation, Arc::clone(&prepared.slot))
    };
    player.handle_track_end(first.generation, &first.track, &first.end_emitted, "finished").await;
    locked(&player.prepared_next).as_mut().unwrap().refresh_at = Some(Instant::now());
    player.poll_transition(generation, 45_000);
    {
        let prepared = locked(&player.prepared_next);
        let prepared = prepared.as_ref().unwrap();
        assert!(!Arc::ptr_eq(&early_slot, &prepared.slot));
        assert!(prepared.refresh_at.is_none());
    }
    player.set_next_track(None);
    assert!(locked(&player.prepared_next).is_none());
    player.shutdown().await;
    server.abort();
}

#[tokio::test]
async fn crossfade_emits_end_then_start_once_and_promotes_without_duplicates() {
    let (player, mut rx, first) = player_with_track().await;
    player
        .begin_fade(
            &first,
            make_track("second"),
            Input::from(Vec::<u8>::new()),
            5_000,
            CrossfadeCurve::Linear,
        )
        .await
        .unwrap();
    assert!(player.has_active_fade());

    signal_overlap(&player).await;
    assert_event(&mut rx, "TrackEndEvent", "first", Some("crossfade"));
    assert_event(&mut rx, "TrackStartEvent", "second", None);
    assert_no_event(&mut rx, "crossfade start emitted extra events");

    player.handle_track_end(first.generation, &first.track, &first.end_emitted, "finished").await;
    assert_no_event(&mut rx, "physical outgoing end duplicated events");
    assert!(!player.has_active_fade());
    let second = locked(&player.current).clone().unwrap();
    assert_ne!(second.generation, first.generation);

    for _ in 0..2 {
        player
            .handle_track_end(second.generation, &second.track, &second.end_emitted, "finished")
            .await;
    }
    assert_event(&mut rx, "TrackEndEvent", "second", Some("finished"));
    assert_no_event(&mut rx, "successor end duplicated");
    assert!(!player.has_active_track());
}

#[tokio::test]
async fn crossfade_off_gapless_emits_end_then_start_once() {
    let (player, mut rx, first) = player_with_track().await;
    player.set_crossfade(Some(Some(CrossfadeOptions {
        duration_ms: 0,
        manual_duration_ms: 0,
        curve: CrossfadeCurve::Linear,
        gapless: true,
    })));
    *locked(&player.next_track) = Some(make_track("second"));
    *locked(&player.prepared_next) = Some(PreparedNext {
        generation: first.generation,
        refresh_at: None,
        task: tokio::spawn(async {}),
        slot: Arc::new(tokio::sync::Mutex::new(Some(Ok(Input::from(Vec::<u8>::new()))))),
    });

    player.handle_track_end(first.generation, &first.track, &first.end_emitted, "finished").await;
    assert_event(&mut rx, "TrackEndEvent", "first", Some("gapless"));
    assert_event(&mut rx, "TrackStartEvent", "second", None);
    assert_no_event(&mut rx, "gapless handoff emitted extra events");

    player.handle_track_end(first.generation, &first.track, &first.end_emitted, "finished").await;
    assert_no_event(&mut rx, "duplicate outgoing end");

    let second = locked(&player.current).clone().unwrap();
    player
        .handle_track_end(second.generation, &second.track, &second.end_emitted, "finished")
        .await;
    assert_event(&mut rx, "TrackEndEvent", "second", Some("finished"));
    assert_no_event(&mut rx, "gapless successor emitted duplicate events");
}

#[tokio::test]
async fn crossfade_disabled_without_gapless_only_emits_outgoing_end() {
    let (player, mut rx, first) = player_with_track().await;
    player.set_crossfade(Some(None));
    *locked(&player.next_track) = Some(make_track("second"));

    player.handle_track_end(first.generation, &first.track, &first.end_emitted, "finished").await;
    assert_event(&mut rx, "TrackEndEvent", "first", Some("finished"));
    assert_no_event(&mut rx, "crossfade-off emitted successor start");
    assert!(locked(&player.next_track).is_some());
    assert!(!player.has_active_track());
}

#[tokio::test]
async fn seek_without_voice_connection_does_not_hang() {
    let (player, _rx, _active) = player_with_track().await;
    tokio::time::timeout(Duration::from_secs(4), player.seek(3_000))
        .await
        .expect("seek must not wait for a voice connection")
        .unwrap();
    assert_eq!(player.snapshot().await.position, 3_000);
}

#[tokio::test]
async fn stop_clears_the_track_and_emits_one_end_before_returning() {
    let (player, mut rx, first) = player_with_track().await;
    player.stop().await;
    assert!(player.snapshot().await.track.is_none());
    assert_event(&mut rx, "TrackEndEvent", "first", Some("stopped"));
    player.handle_track_end(first.generation, &first.track, &first.end_emitted, "stopped").await;
    assert_no_event(&mut rx, "stop emitted a duplicate end");
}

#[tokio::test]
async fn stop_seek_replacement_and_cleanup_close_announced_fade_once() {
    for (reason, operation) in [("stopped", 0u8), ("replaced", 1), ("replaced", 2), ("cleanup", 3)]
    {
        let (player, mut rx, first) = player_with_track().await;
        player
            .begin_fade(
                &first,
                make_track("second"),
                Input::from(Vec::<u8>::new()),
                5_000,
                CrossfadeCurve::Linear,
            )
            .await
            .unwrap();
        signal_overlap(&player).await;
        assert_event(&mut rx, "TrackEndEvent", "first", Some("crossfade"));
        assert_event(&mut rx, "TrackStartEvent", "second", None);

        match operation {
            0 => player.stop().await,
            1 => {
                let _ = tokio::time::timeout(Duration::from_millis(20), player.seek(1_000)).await;
                assert!(locked(&player.next_track).is_some());
            }
            2 => player.clear_fade("replaced").await,
            _ => player.shutdown().await,
        }

        assert_event(&mut rx, "TrackEndEvent", "second", Some(reason));
        assert_no_event(&mut rx, "cancelled fade emitted extra events");
        assert!(!player.has_active_fade());
        player
            .handle_track_end(first.generation, &first.track, &first.end_emitted, "finished")
            .await;
        assert_no_event(&mut rx, "cancelled fade emitted duplicate outgoing end");
    }
}

#[tokio::test]
async fn repeated_fade_after_cancel_still_announces_successor_once() {
    let (player, mut rx, first) = player_with_track().await;
    player
        .begin_fade(
            &first,
            make_track("second"),
            Input::from(Vec::<u8>::new()),
            5_000,
            CrossfadeCurve::Linear,
        )
        .await
        .unwrap();
    signal_overlap(&player).await;
    assert_event(&mut rx, "TrackEndEvent", "first", Some("crossfade"));
    assert_event(&mut rx, "TrackStartEvent", "second", None);

    let _ = tokio::time::timeout(Duration::from_millis(20), player.seek(1_000)).await;
    assert_event(&mut rx, "TrackEndEvent", "second", Some("replaced"));
    let restored = locked(&player.next_track).take().unwrap();
    assert_eq!(restored.info().unwrap().identifier, "second");

    player
        .begin_fade(&first, restored, Input::from(Vec::<u8>::new()), 5_000, CrossfadeCurve::Linear)
        .await
        .unwrap();
    signal_overlap(&player).await;
    assert_event(&mut rx, "TrackStartEvent", "second", None);
    assert_no_event(&mut rx, "repeated fade duplicated outgoing end");

    player.handle_track_end(first.generation, &first.track, &first.end_emitted, "finished").await;
    assert_no_event(&mut rx, "repeated fade promotion emitted duplicates");
}

#[tokio::test]
async fn incoming_end_during_overlap_emits_single_end_and_outgoing_never_duplicates() {
    let (player, mut rx, first) = player_with_track().await;
    player
        .begin_fade(
            &first,
            make_track("second"),
            Input::from(Vec::<u8>::new()),
            5_000,
            CrossfadeCurve::Linear,
        )
        .await
        .unwrap();
    signal_overlap(&player).await;
    assert_event(&mut rx, "TrackEndEvent", "first", Some("crossfade"));
    assert_event(&mut rx, "TrackStartEvent", "second", None);

    let (generation, track, end_emitted) = {
        let guard = locked(&player.fade_state);
        let FadeState::Active(fade) = &*guard else { panic!("expected active crossfade") };
        (fade.in_generation, fade.in_track.make_clone(), Arc::clone(&fade.in_end_emitted))
    };
    for _ in 0..2 {
        player.handle_track_end(generation, &track, &end_emitted, "finished").await;
    }
    assert_event(&mut rx, "TrackEndEvent", "second", Some("finished"));
    assert_no_event(&mut rx, "incoming end emitted duplicates");
    assert!(!player.has_active_fade());
    assert_eq!(locked(&player.current).as_ref().unwrap().generation, first.generation);

    player.handle_track_end(first.generation, &first.track, &first.end_emitted, "finished").await;
    assert_no_event(&mut rx, "outgoing end duplicated after incoming finished");
    assert!(!player.has_active_track());
}

#[tokio::test]
async fn cancel_before_announcement_emits_no_orphan_events() {
    let (player, mut rx, first) = player_with_track().await;
    let second = make_track("second");
    let (in_generation, _handle) = {
        let mut guard = locked(&player.fade_state);
        player.start_fade(
            &mut guard,
            &first,
            &second,
            Input::from(Vec::<u8>::new()),
            5_000,
            CrossfadeCurve::Linear,
        )
    };

    player.clear_fade("stopped").await;
    assert_no_event(&mut rx, "unannounced fade emitted an event");
    player.announce_fade_start(in_generation).await;
    assert_no_event(&mut rx, "cancelled fade was announced later");
    assert!(!player.has_active_fade());
}

#[tokio::test]
async fn outgoing_end_before_announcement_emits_once_and_late_announce_is_noop() {
    let (player, mut rx, first) = player_with_track().await;
    let second = make_track("second");
    let (in_generation, _handle) = {
        let mut guard = locked(&player.fade_state);
        player.start_fade(
            &mut guard,
            &first,
            &second,
            Input::from(Vec::<u8>::new()),
            5_000,
            CrossfadeCurve::Linear,
        )
    };

    player.handle_track_end(first.generation, &first.track, &first.end_emitted, "finished").await;
    assert_event(&mut rx, "TrackEndEvent", "first", Some("crossfade"));
    assert_event(&mut rx, "TrackStartEvent", "second", None);
    player.announce_fade_start(in_generation).await;
    assert_no_event(&mut rx, "late announcement emitted duplicates");
    assert_eq!(locked(&player.current).as_ref().unwrap().generation, in_generation);
}
