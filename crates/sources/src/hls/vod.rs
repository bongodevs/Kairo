use std::collections::HashMap;
use std::future::Future;
use std::io::{self, SeekFrom};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};

use async_trait::async_trait;
use futures_util::future::join_all;
use songbird::input::core::io::MediaSource;
use songbird::input::{
    AsyncAdapterStream, AsyncMediaSource, AudioStream, AudioStreamError, Compose, Input,
};
use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};
use tokio::sync::{Notify, watch};

use super::playlist::{
    Segment, decrypt_segment, extract_ts_audio, fetch_bytes_status, is_mpeg_ts,
    resolve_media_playlist,
};

const PREFETCH_BATCH: usize = 2;
const STREAM_BUFFER_BYTES: usize = 256 * 1024;

pub(crate) struct VodHlsInput {
    client: crate::outbound::MediaClient,
    url: String,
    headers: super::headers::Headers,
    segments: Option<Vec<Segment>>,
}

impl VodHlsInput {
    pub(crate) fn with_cookies(mut self, cookies: Vec<super::Cookie>) -> Self {
        self.headers.cookies = cookies;
        self
    }
    pub(crate) fn new(
        client: crate::outbound::MediaClient,
        url: String,
        headers: Vec<(String, String)>,
    ) -> Self {
        let headers = super::headers::Headers::new(&url, headers);
        Self { client, url, headers, segments: None }
    }
}

impl From<VodHlsInput> for Input {
    fn from(val: VodHlsInput) -> Self {
        Self::Lazy(Box::new(val))
    }
}

#[async_trait]
impl Compose for VodHlsInput {
    fn create(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        Err(AudioStreamError::Unsupported)
    }

    async fn create_async(
        &mut self,
    ) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        let segments = match &self.segments {
            Some(cached) => cached.clone(),
            None => {
                let (_, resolved) =
                    resolve_media_playlist(&self.client, &self.url, &self.headers, false)
                        .await
                        .map_err(|err| AudioStreamError::Fail(err.into()))?;
                let list = resolved.segments;
                if list.is_empty() {
                    return Err(AudioStreamError::Fail(
                        "HLS playlist contained no segments".into(),
                    ));
                }
                self.segments = Some(list.clone());
                list
            }
        };

        let store = Arc::new(Mutex::new(SegmentStore::default()));
        let notify = Arc::new(Notify::new());
        let (cursor_tx, cursor_rx) = watch::channel(0u64);

        let client = self.client.clone();
        let headers = self.headers.clone();
        let worker_store = Arc::clone(&store);
        let worker_notify = Arc::clone(&notify);
        tokio::spawn(async move {
            prefetch_segments(client, headers, segments, worker_store, worker_notify, cursor_rx)
                .await;
        });

        let media = VodHlsStream { store, notify, cursor: cursor_tx, pos: 0, waiter: None };
        let stream = AsyncAdapterStream::new(Box::new(media), STREAM_BUFFER_BYTES);
        Ok(AudioStream { input: Box::new(stream) as Box<dyn MediaSource> })
    }

    fn should_create_async(&self) -> bool {
        true
    }
}

#[derive(Default)]
struct SegmentStore {
    chunks: HashMap<usize, Vec<u8>>,
    cum_len: Vec<u64>,
    total_len: u64,
    finished: bool,
    error: Option<String>,
}

struct VodHlsStream {
    store: Arc<Mutex<SegmentStore>>,
    notify: Arc<Notify>,
    cursor: watch::Sender<u64>,
    pos: u64,
    waiter: Option<Pin<Box<dyn Future<Output = ()> + Send + Sync>>>,
}

impl AsyncRead for VodHlsStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }

        loop {
            if let Some(waiter) = &mut self.waiter {
                ready!(waiter.as_mut().poll(cx));
                self.waiter = None;
            }

            let (copied, error, finished, pending_fut) = {
                let Ok(guard) = self.store.lock() else {
                    return Poll::Ready(Err(io::Error::other("HLS store poisoned")));
                };

                let idx = guard.cum_len.partition_point(|&end| end <= self.pos);
                if let Some(chunk) = guard.chunks.get(&idx) {
                    let chunk_start = if idx == 0 { 0 } else { guard.cum_len[idx - 1] };
                    let offset = usize::try_from(self.pos - chunk_start).unwrap_or(0);
                    let avail = chunk.len().saturating_sub(offset);
                    let copy_len = avail.min(buf.remaining());
                    buf.put_slice(&chunk[offset..offset + copy_len]);
                    (Some((copy_len, copy_len == avail)), None, false, None)
                } else if let Some(err) = &guard.error {
                    (None, Some(err.clone()), false, None)
                } else if guard.finished && self.pos >= guard.total_len {
                    (None, None, true, None)
                } else {
                    let mut fut = Box::pin(Arc::clone(&self.notify).notified_owned());
                    let pending = fut.as_mut().poll(cx).is_pending();
                    (None, None, false, pending.then_some(fut))
                }
            };

            if let Some((copy_len, exhausted)) = copied {
                self.pos += u64::try_from(copy_len).unwrap_or(0);
                if exhausted {
                    self.cursor.send_replace(self.pos);
                }
                return Poll::Ready(Ok(()));
            }
            if let Some(err) = error {
                return Poll::Ready(Err(io::Error::other(err)));
            }
            if finished {
                return Poll::Ready(Ok(()));
            }
            if let Some(fut) = pending_fut {
                self.waiter = Some(fut);
                return Poll::Pending;
            }
        }
    }
}

impl AsyncSeek for VodHlsStream {
    fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        let target: i128 = match position {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(d) => i128::from(self.pos) + i128::from(d),
            SeekFrom::End(d) => {
                let guard =
                    self.store.lock().map_err(|_| io::Error::other("HLS store poisoned"))?;
                if !guard.finished {
                    return Err(io::ErrorKind::Unsupported.into());
                }
                i128::from(guard.total_len) + i128::from(d)
            }
        };
        if target < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        self.pos = u64::try_from(target)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "seek offset overflow"))?;
        self.waiter = None;
        self.cursor.send_replace(self.pos);
        Ok(())
    }

    fn poll_complete(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Poll::Ready(Ok(self.pos))
    }
}

#[async_trait]
impl AsyncMediaSource for VodHlsStream {
    fn is_seekable(&self) -> bool {
        true
    }

    async fn byte_len(&self) -> Option<u64> {
        self.store.lock().ok().filter(|s| s.finished).map(|s| s.total_len)
    }
}

async fn prefetch_segments(
    client: crate::outbound::MediaClient,
    headers: super::headers::Headers,
    segments: Vec<Segment>,
    store: Arc<Mutex<SegmentStore>>,
    notify: Arc<Notify>,
    mut cursor_rx: watch::Receiver<u64>,
) {
    let mut keys: HashMap<String, [u8; 16]> = HashMap::new();
    // Keep byte offsets and demux state so an evicted segment can be read again.
    let mut pids = vec![None];
    while cursor_rx.has_changed().is_ok() {
        let pos = *cursor_rx.borrow_and_update();
        let range = {
            let Ok(mut guard) = store.lock() else { return };
            let first = guard.cum_len.partition_point(|&end| end <= pos);
            let end = (first + PREFETCH_BATCH).min(segments.len());
            guard.chunks.retain(|i, _| (first..end).contains(i));
            (first..end).find(|i| !guard.chunks.contains_key(i)).map(|start| {
                let stop = (start + 1..end).find(|i| guard.chunks.contains_key(i)).unwrap_or(end);
                start..stop
            })
        };
        let Some(range) = range else {
            if cursor_rx.changed().await.is_err() {
                return;
            }
            continue;
        };
        let mut audio_pid = pids[range.start];
        let batch = &segments[range.clone()];
        if keys.len() + batch.len() > 16 {
            keys.clear();
        }
        for seg in batch {
            if let Some(seg_key) = &seg.key
                && !keys.contains_key(&seg_key.uri)
            {
                let key_res = tokio::select! {
                    _ = cursor_rx.wait_for(|_| false) => return,
                    res = super::playlist::fetch_key(&client, &seg_key.uri, &headers) => res,
                };
                match key_res {
                    Ok(raw) => {
                        let Ok(key) = <[u8; 16]>::try_from(raw.as_slice()) else {
                            finish_with_error(&store, &notify, "HLS key is not 16 bytes");
                            return;
                        };
                        keys.insert(seg_key.uri.clone(), key);
                    }
                    Err(err) => {
                        finish_with_error(&store, &notify, err.into_string());
                        return;
                    }
                }
            }
        }

        let fetches =
            batch.iter().map(|seg| fetch_bytes_status(&client, &seg.url, &headers, seg.byte_range));
        let downloaded = tokio::select! {
            _ = cursor_rx.wait_for(|_| false) => return,
            results = join_all(fetches) => results,
        };

        let mut appended = Vec::with_capacity(batch.len());
        for (seg, raw_res) in batch.iter().zip(downloaded) {
            let mut bytes = match raw_res {
                Ok(b) => b,
                Err(err) => {
                    finish_with_error(&store, &notify, err.into_string());
                    return;
                }
            };
            if let Some(seg_key) = &seg.key
                && let Err(err) = decrypt_segment(&keys, seg_key, &mut bytes)
            {
                finish_with_error(&store, &notify, err);
                return;
            }
            if !seg.is_init && is_mpeg_ts(&bytes) {
                bytes = extract_ts_audio(&bytes, &mut audio_pid);
            }
            appended.push((bytes, audio_pid));
        }

        let Ok(mut guard) = store.lock() else { return };
        for (idx, (chunk, pid)) in range.zip(appended) {
            let start = if idx == 0 { 0 } else { guard.cum_len[idx - 1] };
            let end = start + chunk.len() as u64;
            if idx == guard.cum_len.len() {
                guard.total_len = end;
                guard.cum_len.push(end);
                pids.push(pid);
            } else if guard.cum_len[idx] != end {
                guard.error = Some("HLS segment length changed on seek".into());
                notify.notify_waiters();
                return;
            }
            guard.chunks.insert(idx, chunk);
        }
        guard.finished = guard.cum_len.len() == segments.len();
        notify.notify_waiters();
    }
}

fn finish_with_error(
    store: &Arc<Mutex<SegmentStore>>,
    notify: &Arc<Notify>,
    err: impl Into<String>,
) {
    if let Ok(mut guard) = store.lock() {
        guard.error = Some(err.into());
        notify.notify_waiters();
    }
}

#[cfg(test)]
#[tokio::test]
async fn vod_evicts_consumed_payload_and_refetches_on_seek() {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let _ = rustls_rustcrypto::provider().install_default();
    let (addr, server) = super::tests::hls_fixture(|req| {
        let index = req.split_whitespace().nth(1).unwrap()[1..].parse::<usize>().unwrap();
        ((index % 10).to_string().repeat(256 * 1024), "200 OK")
    })
    .await;
    let segments = (0..60)
        .map(|i| Segment {
            url: format!("http://{addr}/{i}"),
            seq: Default::default(),
            is_init: false,
            key: None,
            discontinuity: false,
            byte_range: None,
        })
        .collect();
    let store = Arc::new(Mutex::new(SegmentStore::default()));
    let notify = Arc::new(Notify::new());
    let (tx, rx) = watch::channel(0u64);
    let mut stream = VodHlsStream {
        store: store.clone(),
        notify: notify.clone(),
        cursor: tx,
        pos: 0,
        waiter: None,
    };
    let client = crate::outbound::MediaClient::fixture_loopback(addr);
    let worker = tokio::spawn(prefetch_segments(
        client,
        Default::default(),
        segments,
        store.clone(),
        notify,
        rx,
    ));
    let mut bytes = vec![0; 256 * 1024];
    for i in 0..60 {
        stream.read_exact(&mut bytes).await.unwrap();
        assert!(bytes.iter().all(|&b| b == b'0' + i % 10));
    }
    let retained: usize = {
        let guard = store.lock().unwrap();
        assert!(guard.chunks.len() <= PREFETCH_BATCH);
        assert!(!guard.chunks.contains_key(&1));
        guard.chunks.values().map(Vec::len).sum()
    };
    assert!(retained <= 8 * 1024 * 1024, "retained {retained} payload bytes");
    stream.seek(SeekFrom::Start(256 * 1024)).await.unwrap();
    stream.read_exact(&mut bytes).await.unwrap();
    assert!(bytes.iter().all(|&b| b == b'1'));
    drop(stream);
    tokio::time::timeout(std::time::Duration::from_secs(2), worker).await.unwrap().unwrap();
    server.abort();
}
