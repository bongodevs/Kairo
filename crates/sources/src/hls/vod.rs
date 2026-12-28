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

const PREFETCH_BATCH: usize = 6;
const STREAM_BUFFER_BYTES: usize = 256 * 1024;

pub(crate) struct VodHlsInput {
    client: reqwest::Client,
    url: String,
    headers: Vec<(String, String)>,
    segments: Option<Vec<Segment>>,
}

impl VodHlsInput {
    pub(crate) fn new(
        client: reqwest::Client,
        url: String,
        headers: Vec<(String, String)>,
    ) -> Self {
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
                let mut list = Vec::with_capacity(resolved.segments.len() + 1);
                if let Some(init) = resolved.init_segment {
                    list.push(init);
                }
                list.extend(resolved.segments);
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
        let (stop_tx, stop_rx) = watch::channel(());

        let client = self.client.clone();
        let headers = self.headers.clone();
        let worker_store = Arc::clone(&store);
        let worker_notify = Arc::clone(&notify);
        tokio::spawn(async move {
            prefetch_segments(client, headers, segments, worker_store, worker_notify, stop_rx)
                .await;
        });

        let media = VodHlsStream { store, notify, _stop_tx: stop_tx, pos: 0, waiter: None };
        let stream = AsyncAdapterStream::new(Box::new(media), STREAM_BUFFER_BYTES);
        Ok(AudioStream { input: Box::new(stream) as Box<dyn MediaSource> })
    }

    fn should_create_async(&self) -> bool {
        true
    }
}

#[derive(Default)]
struct SegmentStore {
    chunks: Vec<Vec<u8>>,
    cum_len: Vec<u64>,
    total_len: u64,
    finished: bool,
    error: Option<String>,
}

struct VodHlsStream {
    store: Arc<Mutex<SegmentStore>>,
    notify: Arc<Notify>,
    _stop_tx: watch::Sender<()>,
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

                if self.pos < guard.total_len {
                    let idx = guard.cum_len.partition_point(|&end| end <= self.pos);
                    let chunk_start = if idx == 0 { 0 } else { guard.cum_len[idx - 1] };
                    let offset = usize::try_from(self.pos - chunk_start).unwrap_or(0);
                    let chunk = &guard.chunks[idx];
                    let avail = chunk.len().saturating_sub(offset);
                    let copy_len = avail.min(buf.remaining());
                    buf.put_slice(&chunk[offset..offset + copy_len]);
                    (Some(copy_len), None, false, None)
                } else if let Some(err) = &guard.error {
                    (None, Some(err.clone()), false, None)
                } else if guard.finished {
                    (None, None, true, None)
                } else {
                    let mut fut = Box::pin(Arc::clone(&self.notify).notified_owned());
                    let pending = fut.as_mut().poll(cx).is_pending();
                    (None, None, false, pending.then_some(fut))
                }
            };

            if let Some(copy_len) = copied {
                self.pos += u64::try_from(copy_len).unwrap_or(0);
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
    client: reqwest::Client,
    headers: Vec<(String, String)>,
    segments: Vec<Segment>,
    store: Arc<Mutex<SegmentStore>>,
    notify: Arc<Notify>,
    mut stop_rx: watch::Receiver<()>,
) {
    let mut keys: HashMap<String, [u8; 16]> = HashMap::new();
    let mut audio_pid: Option<u16> = None;

    for batch in segments.chunks(PREFETCH_BATCH) {
        if stop_rx.has_changed().is_err() {
            return;
        }
        for seg in batch {
            if let Some(seg_key) = &seg.key
                && !keys.contains_key(&seg_key.uri)
            {
                let key_res = tokio::select! {
                    _ = stop_rx.changed() => return,
                    res = fetch_bytes_status(&client, &seg_key.uri, &headers, None) => res,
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
            _ = stop_rx.changed() => return,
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
            if !bytes.is_empty() {
                appended.push(bytes);
            }
        }

        if !appended.is_empty()
            && let Ok(mut guard) = store.lock()
        {
            for chunk in appended {
                let next_total = guard.total_len + u64::try_from(chunk.len()).unwrap_or(0);
                guard.total_len = next_total;
                guard.cum_len.push(next_total);
                guard.chunks.push(chunk);
            }
            notify.notify_waiters();
        }
    }

    if let Ok(mut guard) = store.lock() {
        guard.finished = true;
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
