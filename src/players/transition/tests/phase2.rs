use super::*;

#[tokio::test]
async fn replacement_ends_the_old_track_once_before_the_new_start() {
    let (player, mut rx) = test_player(&Default::default()).await;
    player
        .start_with_input(
            make_track("first"),
            Input::from(Vec::<u8>::new()),
            None,
            None,
            true,
            None,
        )
        .await
        .unwrap();
    assert_event(&mut rx, "TrackStartEvent", "first", None);
    let first = locked(&player.current).clone().unwrap();
    player
        .start_with_input(
            make_track("second"),
            Input::from(Vec::<u8>::new()),
            None,
            None,
            true,
            None,
        )
        .await
        .unwrap();
    assert_event(&mut rx, "TrackEndEvent", "first", Some("replaced"));
    assert_event(&mut rx, "TrackStartEvent", "second", None);
    player.handle_track_end(first.generation, &first.track, &first.end_emitted, "replaced").await;
    assert_no_event(&mut rx, "a delayed end callback must not emit a second end event");
}

struct WaitingSuccessor {
    opening: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl kairo_sources::AudioSource for WaitingSuccessor {
    fn name(&self) -> &'static str {
        "waiting-fixture"
    }

    fn can_handle(&self, _: &str) -> bool {
        false
    }

    async fn load(&self, _: &str, _: &kairo_sources::SourceContext) -> kairo_sources::LoadOutcome {
        kairo_sources::LoadOutcome::Empty
    }

    async fn open(&self, _: &Track, _: &kairo_sources::SourceContext) -> Result<Input, String> {
        self.opening.notify_one();
        self.release.notified().await;
        Ok(Input::from(Vec::<u8>::new()))
    }
}

#[derive(Clone, Copy)]
enum Handoff {
    Finish,
    Stop,
    Shutdown,
}

#[tokio::test]
async fn cold_gapless_ends_once_before_starting_the_successor() {
    check_cold_gapless(Handoff::Finish).await;
}

#[tokio::test]
async fn stop_and_shutdown_cancel_an_opening_gapless_successor() {
    check_cold_gapless(Handoff::Stop).await;
    check_cold_gapless(Handoff::Shutdown).await;
}

async fn check_cold_gapless(handoff: Handoff) {
    let mut sources = SourceRegistry::new(
        &AudioSourcesConfig::default(),
        &SourcesConfig::default(),
        &LyricsConfig::default(),
        Duration::from_secs(5),
    )
    .unwrap();
    let opening = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    sources.register(Box::new(WaitingSuccessor {
        opening: Arc::clone(&opening),
        release: Arc::clone(&release),
    }));
    let (player, mut rx) = player_with_sources(sources);
    let mut first = make_track("first");
    let mut live = first.info().unwrap().clone();
    live.is_stream = true;
    live.length = None;
    first.resolve(live, first.source_data().clone());
    player
        .start_with_input(first.make_clone(), Input::from(Vec::<u8>::new()), None, None, true, None)
        .await
        .unwrap();
    assert_event(&mut rx, "TrackStartEvent", "first", None);
    let first = locked(&player.current).clone().unwrap();
    player.set_crossfade(Some(Some(CrossfadeOptions {
        duration_ms: 0,
        manual_duration_ms: 0,
        curve: CrossfadeCurve::Linear,
        gapless: true,
    })));
    let mut next = make_track("second");
    let mut info = next.info().unwrap().clone();
    info.source_name = "waiting-fixture".into();
    next.resolve(info, kairo_core::track::SourceData::None);
    player.set_next_track(Some(next));
    assert!(locked(&player.prepared_next).is_none());

    let finish =
        player.handle_track_end(first.generation, &first.track, &first.end_emitted, "finished");
    tokio::pin!(finish);
    tokio::select! {
        () = &mut finish => panic!("the fixture must still be resolving"),
        () = opening.notified() => {}
        () = tokio::time::sleep(Duration::from_secs(1)) => panic!("the successor never opened"),
    }
    assert_event(&mut rx, "TrackEndEvent", "first", Some("gapless"));
    assert_no_event(&mut rx, "the successor input is still opening");
    match handoff {
        Handoff::Finish => {}
        Handoff::Stop => player.stop().await,
        Handoff::Shutdown => player.shutdown().await,
    }
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(1), finish).await.unwrap();

    if matches!(handoff, Handoff::Finish) {
        assert_event(&mut rx, "TrackStartEvent", "second", None);
    } else {
        assert!(!player.has_active_track(), "the cancelled successor started");
    }
    player.handle_track_end(first.generation, &first.track, &first.end_emitted, "finished").await;
    assert_no_event(&mut rx, "gapless handoff emitted extra events");
}

#[tokio::test]
async fn manual_fade_keeps_the_input_paired_with_its_track() {
    let (player, mut rx, first) = player_with_track().await;
    player.set_crossfade(Some(Some(CrossfadeOptions {
        duration_ms: 0,
        manual_duration_ms: 300,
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

    let events = player.fade_events.lock().await;
    let transition = player.transition_now();
    tokio::pin!(transition);
    tokio::select! {
        biased;
        _ = &mut transition => panic!("the transition should wait for the event gate"),
        () = std::future::ready(()) => {}
    }
    let mut third = make_track("third");
    let mut info = third.info().unwrap().clone();
    info.source_name = "fixture-third".into();
    third.resolve(info, kairo_core::track::SourceData::None);
    player.set_next_track(Some(third));
    let third_slot = Arc::clone(&locked(&player.prepared_next).as_ref().unwrap().slot);
    drop(events);
    let result = tokio::time::timeout(Duration::from_secs(1), transition).await.unwrap();

    assert!(
        locked(&player.prepared_next)
            .as_ref()
            .is_some_and(|prep| Arc::ptr_eq(&prep.slot, &third_slot)),
        "the earlier transition consumed the new nextTrack preparation"
    );
    result.unwrap();
    signal_overlap(&player).await;
    assert_event(&mut rx, "TrackEndEvent", "first", Some("crossfade"));
    assert_event(&mut rx, "TrackStartEvent", "second", None);
    player.handle_track_end(first.generation, &first.track, &first.end_emitted, "finished").await;
    assert_no_event(&mut rx, "the manual transition emitted duplicate events");
}

#[tokio::test]
async fn automatic_fade_under_200_ms_begins() {
    let (player, mut rx, current) = player_with_track().await;
    let next = make_track("second");
    let slot = Arc::new(tokio::sync::Mutex::new(Some(Ok(Input::from(Vec::<u8>::new())))));
    *locked(&player.fade_state) = FadeState::Pending(PendingFade {
        out_generation: current.generation,
        in_track: next.make_clone(),
        slot: Arc::clone(&slot),
        task: tokio::spawn(async {}),
    });
    player
        .run_auto_fade(
            current,
            next,
            CrossfadeOptions {
                duration_ms: 100,
                manual_duration_ms: 100,
                curve: CrossfadeCurve::Linear,
                gapless: false,
            },
            Some(60_000),
            slot,
        )
        .await;
    assert_no_event(&mut rx, "the short fade has not entered overlap");
    signal_overlap(&player).await;
    assert_event(&mut rx, "TrackEndEvent", "first", Some("crossfade"));
    assert_event(&mut rx, "TrackStartEvent", "second", None);
    assert_no_event(&mut rx, "the short fade emitted extra events");
}

#[tokio::test]
async fn paused_fade_does_not_announce_overlap() {
    let (player, mut rx, first) = player_with_track().await;
    player.set_paused(true);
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

    assert_no_event(&mut rx, "neither track can enter audible overlap while paused");
    player.set_paused(false);
    assert_no_event(&mut rx, "resuming before overlap must not announce the fade");
    signal_overlap(&player).await;
    assert_event(&mut rx, "TrackEndEvent", "first", Some("crossfade"));
    assert_event(&mut rx, "TrackStartEvent", "second", None);
    signal_overlap(&player).await;
    player.handle_track_end(first.generation, &first.track, &first.end_emitted, "finished").await;
    assert_no_event(&mut rx, "a second signal or physical end must not duplicate events");
}

#[tokio::test]
async fn failing_incoming_track_does_not_end_the_outgoing_track_early() {
    let (player, mut rx, first) = player_with_track().await;
    let second = make_track("second");
    player
        .begin_fade(
            &first,
            second.make_clone(),
            Input::from(Vec::<u8>::new()),
            500,
            CrossfadeCurve::Linear,
        )
        .await
        .unwrap();
    let (generation, ended) = {
        let state = locked(&player.fade_state);
        let FadeState::Active(fade) = &*state else {
            panic!("expected active crossfade");
        };
        (fade.in_generation, Arc::clone(&fade.in_end_emitted))
    };

    player.handle_track_end(generation, &second, &ended, "loadFailed").await;
    assert_no_event(&mut rx, "the incoming failure must not end the outgoing track");
    assert_eq!(locked(&player.current).as_ref().unwrap().generation, first.generation);
    player.handle_track_end(first.generation, &first.track, &first.end_emitted, "finished").await;
    assert_event(&mut rx, "TrackEndEvent", "first", Some("finished"));
    assert_no_event(&mut rx, "only the outgoing track reached playback");
}

struct FailingSuccessor;

#[async_trait::async_trait]
impl kairo_sources::AudioSource for FailingSuccessor {
    fn name(&self) -> &'static str {
        "failing-fixture"
    }

    fn can_handle(&self, _: &str) -> bool {
        false
    }

    async fn load(&self, _: &str, _: &kairo_sources::SourceContext) -> kairo_sources::LoadOutcome {
        kairo_sources::LoadOutcome::Empty
    }

    async fn open(&self, _: &Track, _: &kairo_sources::SourceContext) -> Result<Input, String> {
        Err(String::from("boom"))
    }
}

fn fixture_track(id: &str, source_name: &str) -> Track {
    let mut track = make_track(id);
    let mut info = track.info().unwrap().clone();
    info.source_name = source_name.into();
    track.resolve(info, kairo_core::track::SourceData::None);
    track
}

#[tokio::test]
async fn manual_fade_zero_duration_respects_stop_play_and_open_failure() {
    // Case A: stop() ran before run_manual_fade entered fade_events (self.current still stale).
    let (player, mut rx, first) = player_with_track().await;
    player.stop().await;
    player
        .run_manual_fade(first.clone(), make_track("second"), None, 0, CrossfadeCurve::Linear)
        .await
        .unwrap();
    assert_event(&mut rx, "TrackEndEvent", "first", Some("stopped"));
    assert_no_event(&mut rx, "stopped track must not emit gapless or restart");
    assert!(locked(&player.current).is_none());

    // Case B: open_input failure must not emit gapless end before opening succeeds.
    let mut sources = SourceRegistry::new(
        &AudioSourcesConfig::default(),
        &SourcesConfig::default(),
        &LyricsConfig::default(),
        Duration::from_secs(5),
    )
    .unwrap();
    sources.register(Box::new(FailingSuccessor));
    let (player, mut rx) = player_with_sources(sources);
    player
        .start_with_input(
            make_track("first"),
            Input::from(Vec::<u8>::new()),
            None,
            None,
            true,
            None,
        )
        .await
        .unwrap();
    assert_event(&mut rx, "TrackStartEvent", "first", None);
    let first = locked(&player.current).clone().unwrap();
    let err = player
        .run_manual_fade(
            first.clone(),
            fixture_track("second", "failing-fixture"),
            None,
            0,
            CrossfadeCurve::Linear,
        )
        .await
        .unwrap_err();
    assert!(err.contains("boom"));
    assert_no_event(&mut rx, "failed open_input must not emit gapless end");
    assert_eq!(locked(&player.current).as_ref().unwrap().generation, first.generation);

    // Case C: stop() while open_input is suspended must win cleanly.
    let mut sources = SourceRegistry::new(
        &AudioSourcesConfig::default(),
        &SourcesConfig::default(),
        &LyricsConfig::default(),
        Duration::from_secs(5),
    )
    .unwrap();
    let opening = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    sources.register(Box::new(WaitingSuccessor {
        opening: Arc::clone(&opening),
        release: Arc::clone(&release),
    }));
    let (player, mut rx) = player_with_sources(sources);
    player
        .start_with_input(
            make_track("first"),
            Input::from(Vec::<u8>::new()),
            None,
            None,
            true,
            None,
        )
        .await
        .unwrap();
    assert_event(&mut rx, "TrackStartEvent", "first", None);
    let first = locked(&player.current).clone().unwrap();
    let next = fixture_track("second", "waiting-fixture");
    let task_player = Arc::clone(&player);
    let fade = tokio::spawn(async move {
        task_player.run_manual_fade(first, next, None, 0, CrossfadeCurve::Linear).await
    });
    opening.notified().await;
    player.stop().await;
    release.notify_one();
    fade.await.unwrap().unwrap();
    while let Ok(msg) = rx.try_recv() {
        let json: serde_json::Value = serde_json::from_str(&msg).unwrap();
        let kind = json.get("type").and_then(serde_json::Value::as_str);
        let reason = json.get("reason").and_then(serde_json::Value::as_str);
        let id = json.pointer("/track/info/identifier").and_then(serde_json::Value::as_str);
        assert_ne!(reason, Some("gapless"), "stop during open_input must not emit gapless: {json}");
        assert_ne!(
            (kind, id),
            (Some("TrackStartEvent"), Some("second")),
            "stop during open_input must not restart playback: {json}"
        );
    }
    assert_ne!(
        locked(&player.current)
            .as_ref()
            .and_then(|c| c.track.info())
            .map(|i| i.identifier.as_str()),
        Some("second")
    );

    // Case D: normal duration-0 manual transition emits gapless end then next start.
    let mut sources = SourceRegistry::new(
        &AudioSourcesConfig::default(),
        &SourcesConfig::default(),
        &LyricsConfig::default(),
        Duration::from_secs(5),
    )
    .unwrap();
    let opening = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    sources.register(Box::new(WaitingSuccessor {
        opening: Arc::clone(&opening),
        release: Arc::clone(&release),
    }));
    let (player, mut rx) = player_with_sources(sources);
    player
        .start_with_input(
            make_track("first"),
            Input::from(Vec::<u8>::new()),
            None,
            None,
            true,
            None,
        )
        .await
        .unwrap();
    assert_event(&mut rx, "TrackStartEvent", "first", None);
    let first = locked(&player.current).clone().unwrap();
    let next = fixture_track("second", "waiting-fixture");
    let task_player = Arc::clone(&player);
    let fade = tokio::spawn(async move {
        task_player.run_manual_fade(first, next, None, 0, CrossfadeCurve::Linear).await
    });
    opening.notified().await;
    assert_no_event(&mut rx, "gapless end must not emit before open_input succeeds");
    release.notify_one();
    fade.await.unwrap().unwrap();
    assert_event(&mut rx, "TrackEndEvent", "first", Some("gapless"));
    assert_event(&mut rx, "TrackStartEvent", "second", None);
}
