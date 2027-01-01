use super::*;

#[tokio::test]
async fn live_queue_waits_for_room_for_the_whole_chunk() {
    let queue = Arc::new(Mutex::new(LiveQueue::default()));
    let data = Arc::new(Notify::new());
    let space = Arc::new(Notify::new());
    let (stop_tx, mut stop_rx) = watch::channel(());
    assert!(
        push_bounded(&queue, &data, &space, &mut stop_rx, vec![0; MAX_LIVE_BUFFER_BYTES - 1]).await
    );

    let mut next = std::pin::pin!(push_bounded(&queue, &data, &space, &mut stop_rx, vec![0; 2]));
    let mut context = Context::from_waker(std::task::Waker::noop());
    assert!(next.as_mut().poll(&mut context).is_pending());
    assert!(queue.lock().unwrap().buffered_bytes <= MAX_LIVE_BUFFER_BYTES);
    drop(stop_tx);
    assert!(!next.await);
}

#[tokio::test]
async fn live_queue_streams_oversized_segments_in_order() {
    use tokio::io::AsyncReadExt;

    let (stop_tx, mut stop_rx) = watch::channel(());
    let queue = Arc::new(Mutex::new(LiveQueue::default()));
    let data = Arc::new(Notify::new());
    let space = Arc::new(Notify::new());
    let mut stream = LiveHlsStream {
        queue: Arc::clone(&queue),
        data_notify: Arc::clone(&data),
        space_notify: Arc::clone(&space),
        _stop_tx: stop_tx,
        waiter: None,
    };
    let mut bytes = vec![1; MAX_LIVE_BUFFER_BYTES];
    bytes.push(2);
    let mut push = std::pin::pin!(push_bounded(&queue, &data, &space, &mut stop_rx, bytes.clone()));
    let mut context = Context::from_waker(std::task::Waker::noop());
    assert!(push.as_mut().poll(&mut context).is_pending());
    assert_eq!(queue.lock().unwrap().buffered_bytes, MAX_LIVE_BUFFER_BYTES);
    let mut output = vec![0; bytes.len()];
    let (wrote, read) = tokio::join!(push, stream.read_exact(&mut output));
    assert!(wrote);
    read.unwrap();
    assert!(output == bytes);
}

#[tokio::test]
async fn partial_read_releases_buffered_bytes_for_producer() {
    use tokio::io::AsyncReadExt;

    let (stop_tx, mut stop_rx) = watch::channel(());
    let queue = Arc::new(Mutex::new(LiveQueue::default()));
    let data = Arc::new(Notify::new());
    let space = Arc::new(Notify::new());
    let mut stream = LiveHlsStream {
        queue: Arc::clone(&queue),
        data_notify: Arc::clone(&data),
        space_notify: Arc::clone(&space),
        _stop_tx: stop_tx,
        waiter: None,
    };

    assert!(
        push_bounded(&queue, &data, &space, &mut stop_rx, vec![7; MAX_LIVE_BUFFER_BYTES]).await
    );
    let mut small = [0u8; 4];
    stream.read_exact(&mut small).await.unwrap();
    assert_eq!(queue.lock().unwrap().buffered_bytes, MAX_LIVE_BUFFER_BYTES - 4);
    assert!(push_bounded(&queue, &data, &space, &mut stop_rx, vec![9; 4]).await);
    assert_eq!(queue.lock().unwrap().buffered_bytes, MAX_LIVE_BUFFER_BYTES);
}

#[test]
fn sequence_zero_and_unsequenced_ranges_keep_distinct_identities() {
    let base = Url::parse("https://media.example/stream").unwrap();
    for prefix in ["", "#EXT-X-MEDIA-SEQUENCE:0\n"] {
        let text = format!("#EXTM3U\n{prefix}#EXT-X-BYTERANGE:4@0\na\n#EXT-X-BYTERANGE:4\na\n");
        let playlist = parse_media_playlist(&base, &text).unwrap();
        let mut seen = SeenSegments::default();
        for seg in playlist.segments {
            assert!(seen.is_new(&seg));
            seen.mark(&seg);
            assert!(!seen.is_new(&seg));
        }
    }
}
