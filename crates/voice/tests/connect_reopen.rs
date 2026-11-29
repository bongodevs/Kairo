use super::*;
/// A leave request the pump has not read yet: the close goes out on the wire before the report,
/// and a close we asked for is reported as ours.
#[tokio::test]
async fn leaving_on_request_closes_the_socket_before_it_reports() {
    let mut connection = attached(vec![]).await;
    let lifecycle = connection.lifecycle();
    lifecycle.disconnect().await.expect("the pump has not started yet");
    let closing = connection.run().await.expect("our close ends the pump");
    assert_eq!(closing, Disconnect::local(1000, ""));
    assert_eq!(
        connection.socket.closed,
        Some((1000, String::new())),
        "the peer is told we left, not left to guess"
    );
    assert!(
        matches!(lifecycle.disconnect().await, Err(ConnectionError::Stopped)),
        "the queue closes with the connection"
    );
}

/// The code a voice host understands as "give me another one": an unguarded run ends on it, so
/// a host that does not supervise still reports a retryable close.
#[tokio::test]
async fn a_reconnect_request_ends_the_run_with_the_code_that_asks_for_one() {
    let mut connection = attached(vec![]).await;
    let lifecycle = connection.lifecycle();
    lifecycle.reconnect().await.expect("the pump has not started yet");
    let closing = connection.run().await.expect("the request ends the pump");
    assert_eq!(closing, Disconnect::local(4900, RECONNECT_REASON));
    assert_eq!(
        connection.socket.closed,
        Some((4900, RECONNECT_REASON.to_owned())),
        "the peer is told we are leaving for another host, not that we are done"
    );
}

/// Leaving on purpose is not an outage: the guarded pump reports it and never dials again.
#[tokio::test]
async fn leaving_on_request_never_dials_another_gateway() {
    let voice = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server = voice.local_addr().unwrap();
    let (dialled, saw) = mpsc::channel(1);
    drop(saw);
    let mut network = Reconnects { server, next: VecDeque::new(), dialled, intros: Vec::new() };
    let (mut connection, gateway) = driven(server).await;
    let lifecycle = connection.lifecycle();
    lifecycle.disconnect().await.expect("the pump has not started yet");
    drop(gateway);
    let closing =
        connection.pump_retrying(&mut NoFrames, &mut network).await.expect("the supervisor runs");
    assert_eq!(closing, Disconnect::local(1000, ""));
    assert!(
        network.intros.is_empty(),
        "a session we ended is not one worth re-opening: {:?}",
        network.intros
    );
}

#[tokio::test]
async fn leaving_interrupts_reconnect_backoff() {
    let voice = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server = voice.local_addr().unwrap();
    let (dialled, saw) = mpsc::channel(1);
    drop(saw);
    let mut network = Reconnects { server, next: VecDeque::new(), dialled, intros: Vec::new() };
    let (mut connection, gateway) = driven(server).await;
    let lifecycle = connection.lifecycle();
    gateway.send(Inbound::Closed(4015, "retry".into())).await.expect("pump input");
    let driver = tokio::spawn(async move {
        connection.pump_retrying(&mut NoFrames, &mut network).await.expect("supervisor")
    });
    tokio::task::yield_now().await;
    lifecycle.disconnect().await.expect("queue open");
    let closing = tokio::time::timeout(Duration::from_millis(100), driver)
        .await
        .expect("disconnect does not wait for backoff")
        .expect("driver task");
    assert_eq!(closing, Disconnect::local(1000, ""));
}

/// The whole point of a resume: another gateway socket, the same voice session. UDP, transport
/// key, DAVE state, RTP clock and speaking state stay in place; no protocol selection is repeated.
#[tokio::test(start_paused = true)]
async fn a_retryable_close_reopens_the_gateway_and_keeps_the_session() {
    let voice = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server = voice.local_addr().unwrap();
    let (second, queue) = mpsc::channel(8);
    let (dialled, mut saw) = mpsc::channel(4);
    let mut network = Reconnects {
        server,
        next: VecDeque::from([(42u32, true, Vec::new(), queue)]),
        dialled,
        intros: Vec::new(),
    };
    let (mut connection, gateway) = driven(server).await;
    let key = session_description(0, &[0x5au8; KEY_LEN], XCHACHA_MODE);
    gateway.send(text(&key)).await.expect("the pump has not started");
    tokio::task::yield_now().await;
    let frames = connection.frames();
    let speaking = connection.speaking();
    speaking.set(SPEAKING_MICROPHONE).await.expect("live");
    frames.notify().await.expect("live");
    let mut source = Scripted::new((0..6).map(|n| Some(vec![0xa1u8; 4 + n])));
    let driver = tokio::spawn(async move {
        let closing =
            connection.pump_retrying(&mut source, &mut network).await.expect("the supervisor runs");
        (closing, network.intros, connection.frame_stats(), connection.socket.sent)
    });

    pace(3).await;
    let before = read_datagrams(&voice);
    assert_eq!(
        stream_of(&before),
        [(0, 7), (960, 7), (1920, 7)],
        "three frames on the first READY's ssrc"
    );
    let last_seq = rtp_shape(before.last().expect("three frames")).0;

    // Where the session had reached, then the voice host goes away.
    gateway
        .send(text(r#"{"op":12,"seq":9,"d":{"user_id":"9","audio_ssrc":5}}"#))
        .await
        .expect("the pump is live");
    gateway
        .send(Inbound::Closed(4015, "the voice host died".to_owned()))
        .await
        .expect("the pump is live");
    saw.recv().await.expect("a second gateway was dialled");

    // A successful op-9 resume keeps the media path and key. The paused schedule restarts now
    // instead of treating the reconnect delay as dropped audio.
    tokio::task::yield_now().await;
    pace(2).await;
    let after = read_datagrams(&voice);
    assert_eq!(
        stream_of(&after),
        [(2880, 7), (3840, 7), (4800, 7)],
        "resume keeps the original UDP stream and continues its audio clock"
    );
    assert_eq!(
        after.iter().map(|packet| rtp_shape(packet).0).collect::<Vec<_>>(),
        [last_seq + 1, last_seq + 2, last_seq + 3],
        "one sequence number per datagram, across the reconnect"
    );

    second.send(Inbound::Closed(1000, "the run ended".to_owned())).await.expect("the pump is live");
    let (closing, intros, stats, sent) = driver.await.expect("the supervisor finishes");
    assert_eq!(
        intros,
        [Intro::Resume(9)],
        "the server still holds the session at the frame we last saw"
    );
    assert_eq!(
        closing,
        Disconnect::remote(1000, "the run ended"),
        "the close the app is told about is the one that ended the run"
    );
    assert_eq!(
        stats,
        FrameStats { sent: 6, skipped: 0 },
        "the reconnect delay is not counted as dropped audio"
    );
    assert_eq!(
        sent.len(),
        1,
        "a successful resume sends only op 7, not backend/select/video/speaking"
    );
}

#[tokio::test(start_paused = true)]
async fn rebind_resets_dave_state_for_fresh_session() {
    let voice = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server = voice.local_addr().unwrap();
    let (second, queue) = mpsc::channel(8);
    let (dialled, mut saw) = mpsc::channel(4);
    let key = session_description(1, &[0x5au8; KEY_LEN], XCHACHA_MODE);
    let mut network = Reconnects {
        server,
        next: VecDeque::from([(42u32, false, Vec::new(), queue)]),
        dialled,
        intros: Vec::new(),
    };
    let (mut connection, gateway) = driven(server).await;
    gateway.send(text(&key)).await.expect("pump input");
    tokio::task::yield_now().await;

    gateway.send(Inbound::Closed(4006, "session invalid".to_owned())).await.expect("pump input");
    let driver = tokio::spawn(async move {
        let closing = connection.pump_retrying(&mut NoFrames, &mut network).await;
        (closing, connection.session.dave.protocol_version())
    });

    saw.recv().await.expect("second gateway dialled");
    tokio::task::yield_now().await;
    second.send(Inbound::Closed(1000, "done".to_owned())).await.expect("pump input");

    let (closing, dave_version_after_rebind) = driver.await.expect("driver finishes");
    assert_eq!(closing.expect("clean remote close"), Disconnect::remote(1000, "done"));
    assert_eq!(
        dave_version_after_rebind, 0,
        "rebind starts a fresh voice session and must reset DAVE protocol state"
    );
}

#[tokio::test(start_paused = true)]
async fn rebind_restarts_frame_pacing_after_session_description() {
    let voice = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server = voice.local_addr().unwrap();
    let (second, queue) = mpsc::channel(8);
    let (dialled, mut saw) = mpsc::channel(4);
    let key = session_description(0, &[0x5au8; KEY_LEN], XCHACHA_MODE);
    let mut network = Reconnects {
        server,
        next: VecDeque::from([(42u32, false, vec![text(&key)], queue)]),
        dialled,
        intros: Vec::new(),
    };
    let (mut connection, gateway) = driven(server).await;
    gateway.send(text(&key)).await.expect("pump input");
    tokio::task::yield_now().await;
    let frames = connection.frames();
    let speaking = connection.speaking();
    speaking.set(SPEAKING_MICROPHONE).await.expect("live");
    frames.notify().await.expect("live");
    let mut source = Scripted::new((0..6).map(|n| Some(vec![0xa1u8; 4 + n])));
    let driver =
        tokio::spawn(async move { connection.pump_retrying(&mut source, &mut network).await });

    pace(2).await;
    let before = read_datagrams(&voice);
    assert_eq!(before.len(), 2, "two frames sent before session invalidation");

    gateway.send(Inbound::Closed(4006, "session invalid".to_owned())).await.expect("pump input");
    saw.recv().await.expect("second gateway dialled");

    tokio::task::yield_now().await;
    pace(3).await;
    let after = read_datagrams(&voice);
    assert!(
        !after.is_empty(),
        "audio frames must resume flowing after rebind + OP_SESSION_DESCRIPTION"
    );

    second.send(Inbound::Closed(1000, "done".to_owned())).await.expect("pump input");
    let _ = driver.await.expect("driver finishes");
}

#[tokio::test(start_paused = true)]
async fn rebind_syncs_runtime_deafen_and_clears_unwanted_video_ssrcs() {
    let voice = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server = voice.local_addr().unwrap();
    let (second, queue) = mpsc::channel(8);
    let (dialled, mut saw) = mpsc::channel(4);
    let key = session_description(0, &[0x5au8; KEY_LEN], XCHACHA_MODE);
    let mut network = Reconnects {
        server,
        next: VecDeque::from([(42u32, false, Vec::new(), queue)]),
        dialled,
        intros: Vec::new(),
    };
    let (mut connection, gateway) = driven(server).await;
    gateway.send(text(&key)).await.expect("pump input");
    gateway
        .send(text(r#"{"op":12,"d":{"user_id":"55","audio_ssrc":9,"video_ssrc":777}}"#))
        .await
        .expect("pump input");
    let deafen = connection.deafen();
    deafen.set(true).await.expect("live");

    let driver = tokio::spawn(async move {
        let closing = connection.pump_retrying(&mut NoFrames, &mut network).await;
        (closing, connection.socket.sent)
    });

    tokio::task::yield_now().await;
    gateway.send(Inbound::Closed(4006, "session invalid".to_owned())).await.expect("pump input");
    saw.recv().await.expect("second gateway dialled");
    tokio::task::yield_now().await;
    deafen.set(false).await.expect("live after rebind");
    tokio::task::yield_now().await;
    second.send(Inbound::Closed(1000, "done".to_owned())).await.expect("pump input");

    let (closing, sent) = driver.await.expect("driver finishes");
    assert_eq!(closing.expect("clean close"), Disconnect::remote(1000, "done"));
    let sink_wants_msgs: Vec<Value> = sent
        .iter()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .filter(|v| v["op"] == 15)
        .collect();
    assert!(
        sink_wants_msgs.iter().any(|v| v["d"] == serde_json::json!({ "any": 0 })),
        "rebind should emit OP_MEDIA_SINK_WANTS {{any: 0}}; got {sink_wants_msgs:?}"
    );
    let last_sink = sink_wants_msgs.last().expect("at least one op 15");
    assert_eq!(
        last_sink["d"],
        serde_json::json!({ "any": 100 }),
        "unwanted_video_ssrcs from old session must be cleared on rebind; got {sink_wants_msgs:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn reconnect_request_during_backoff_dials_instead_of_stopping() {
    let voice = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server = voice.local_addr().unwrap();
    let (second, queue) = mpsc::channel(8);
    let (dialled, mut saw) = mpsc::channel(4);
    let mut network = Reconnects {
        server,
        next: VecDeque::from([(7u32, true, Vec::new(), queue)]),
        dialled,
        intros: Vec::new(),
    };
    let (mut connection, gateway) = driven(server).await;
    let lifecycle = connection.lifecycle();
    gateway.send(Inbound::Closed(4015, "retry".into())).await.expect("pump input");
    let driver = tokio::spawn(async move {
        let closing =
            connection.pump_retrying(&mut NoFrames, &mut network).await.expect("supervisor");
        (closing, network.intros)
    });
    tokio::task::yield_now().await;
    lifecycle.reconnect().await.expect("queue open");
    saw.recv().await.expect("second gateway should be dialled instead of stopping");
    second.send(Inbound::Closed(1000, "done".into())).await.expect("close");
    let (closing, intros) = driver.await.expect("driver finishes");
    assert_eq!(closing, Disconnect::remote(1000, "done"));
    assert_eq!(intros.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn ready_before_udp_discovery_failure_marks_session_resumable() {
    let udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let udp_addr = udp.local_addr().unwrap();
    let udp_port = udp_addr.port();
    let dead_udp = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let dead_port = dead_udp.local_addr().unwrap().port();

    let server_task = tokio::spawn(async move {
        let mut pkt = [0u8; 74];
        if let Ok((74, from)) = udp.recv_from(&mut pkt).await {
            pkt[0..2].copy_from_slice(&[0, 2]);
            let ip = from.ip().to_string();
            pkt[8..8 + ip.len()].copy_from_slice(ip.as_bytes());
            pkt[72..74].copy_from_slice(&from.port().to_be_bytes());
            let _ = udp.send_to(&pkt, from).await;
        }
    });

    struct DiscoveryRedial {
        scripts: VecDeque<(Vec<Inbound>, mpsc::Receiver<Inbound>)>,
    }

    impl Redial<LiveSocket> for DiscoveryRedial {
        async fn redial(
            &mut self,
            target: &VoiceTarget,
            intro: Intro,
        ) -> Result<Reopened<LiveSocket>, crate::connection::reopen::RedialError> {
            let (frames, queue) = self.scripts.pop_front().expect("script for attempt");
            let gateway = Gateway::establish(
                LiveSocket::new(frames, queue),
                target,
                intro,
                VoiceConfig::default(),
            )
            .await?;
            crate::connection::reopen::open_reopened(gateway, intro, &VoiceConfig::default()).await
        }
    }

    let (_tx0, q1) = mpsc::channel(4);
    let (tx1, rx1) = mpsc::channel(4);
    let (mut connection, gateway) = driven(udp_addr).await;
    let key = session_description(0, &[0x5au8; KEY_LEN], XCHACHA_MODE);
    gateway.send(text(&key)).await.unwrap();
    // Initial session gets 4006 (clears Retry::resumable, triggers Intro::Identify on attempt 1).
    gateway.send(Inbound::Closed(4006, "session lost".into())).await.unwrap();

    // Attempt 1 receives OP_HELLO + OP_READY, then closes 4006 before UDP discovery finishes.
    let attempt1 = vec![
        text(r#"{"op":8,"d":{"heartbeat_interval":45000}}"#),
        text(&format!(
            r#"{{"op":2,"seq":1,"d":{{"ip":"127.0.0.1","port":{dead_port},"ssrc":2,"modes":["{XCHACHA_MODE}"]}}}}"#
        )),
        Inbound::Closed(4006, "lost during discovery".into()),
    ];
    // Attempt 2 is only allowed if Attempt 1's OP_READY restored Retry::resumable = true.
    let attempt2 = vec![
        text(r#"{"op":8,"d":{"heartbeat_interval":45000}}"#),
        text(&format!(
            r#"{{"op":2,"seq":1,"d":{{"ip":"127.0.0.1","port":{udp_port},"ssrc":3,"modes":["{XCHACHA_MODE}"]}}}}"#
        )),
    ];
    let mut redial = DiscoveryRedial { scripts: VecDeque::from([(attempt1, q1), (attempt2, rx1)]) };
    let driver = tokio::spawn(async move {
        connection
            .pump_retrying(&mut NoFrames, &mut redial)
            .await
            .expect("pump_retrying should recover after OP_READY")
    });
    server_task.await.unwrap();
    tx1.send(Inbound::Closed(1000, "recovered".into())).await.unwrap();
    let closing = driver.await.unwrap();
    assert_eq!(closing, Disconnect::remote(1000, "recovered"));
    drop(dead_udp);
}

#[tokio::test]
async fn session_loss_4006_superseded_by_disconnect_during_backoff_skips_reidentify() {
    let voice = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server = voice.local_addr().unwrap();
    let (dialled, saw) = mpsc::channel(1);
    drop(saw);
    let mut network = Reconnects { server, next: VecDeque::new(), dialled, intros: Vec::new() };
    let (mut connection, gateway) = driven(server).await;
    let lifecycle = connection.lifecycle();
    gateway
        .send(Inbound::Closed(4006, "Session is no longer valid.".into()))
        .await
        .expect("pump input");
    let driver = tokio::spawn(async move {
        let closing =
            connection.pump_retrying(&mut NoFrames, &mut network).await.expect("supervisor");
        (closing, network.intros)
    });
    tokio::task::yield_now().await;
    lifecycle.disconnect().await.expect("queue open");
    let (closing, intros) = tokio::time::timeout(Duration::from_millis(100), driver)
        .await
        .expect("disconnect does not wait for 4006 backoff")
        .expect("driver task");
    assert_eq!(closing, Disconnect::local(1000, ""));
    assert!(intros.is_empty(), "superseded 4006 must not dial Intro::Identify: {intros:?}");
}
