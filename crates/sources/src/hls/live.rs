use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io::{self, SeekFrom};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};
use std::time::Duration;

use async_trait::async_trait;
use reqwest::Url;
use songbird::input::core::io::MediaSource;
use songbird::input::{
    AsyncAdapterStream, AsyncMediaSource, AudioStream, AudioStreamError, Compose, Input,
};
use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};
use tokio::sync::{Notify, watch};

use super::playlist::{
    MediaPlaylist, Segment, decrypt_segment, extract_ts_audio, fetch_bytes_status, fetch_text,
    is_mpeg_ts, parse_media_playlist, resolve_media_playlist, strip_id3v2,
};

const STREAM_BUFFER_BYTES: usize = 256 * 1024;
const MAX_LIVE_BUFFER_BYTES: usize = 2 * 1024 * 1024;
const LIVE_INITIAL_SEGMENTS: usize = 3;
const MAX_SEEN_URIS: usize = 64;
const MAX_CACHED_KEYS: usize = 16;
const MAX_STALLED_POLLS: usize = 12;

pub(crate) struct LiveHlsInput {
    client: crate::outbound::MediaClient,
    url: String,
    headers: super::headers::Headers,
}

impl LiveHlsInput {
    pub(crate) fn new(
        client: crate::outbound::MediaClient,
        url: String,
        headers: Vec<(String, String)>,
    ) -> Self {
        let headers = super::headers::Headers::new(&url, headers);
        Self { client, url, headers }
    }
}

impl From<LiveHlsInput> for Input {
    fn from(val: LiveHlsInput) -> Self {
        Self::Lazy(Box::new(val))
    }
}

#[async_trait]
impl Compose for LiveHlsInput {
    fn create(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        Err(AudioStreamError::Unsupported)
    }

    async fn create_async(
        &mut self,
    ) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        let (media_url, initial) =
            resolve_media_playlist(&self.client, &self.url, &self.headers, true)
                .await
                .map_err(|err| AudioStreamError::Fail(err.into()))?;
        if initial.segments.is_empty() {
            return Err(AudioStreamError::Fail("HLS playlist contained no segments".into()));
        }

        let queue = Arc::new(Mutex::new(LiveQueue::default()));
        let data_notify = Arc::new(Notify::new());
        let space_notify = Arc::new(Notify::new());
        let (stop_tx, stop_rx) = watch::channel(());

        let client = self.client.clone();
        let headers = self.headers.clone();
        let worker_queue = Arc::clone(&queue);
        let worker_data = Arc::clone(&data_notify);
        let worker_space = Arc::clone(&space_notify);
        tokio::spawn(async move {
            stream_live_segments(
                client,
                headers,
                media_url,
                initial,
                worker_queue,
                worker_data,
                worker_space,
                stop_rx,
            )
            .await;
        });

        let media =
            LiveHlsStream { queue, data_notify, space_notify, _stop_tx: stop_tx, waiter: None };
        let stream = AsyncAdapterStream::new(Box::new(media), STREAM_BUFFER_BYTES);
        Ok(AudioStream { input: Box::new(stream) as Box<dyn MediaSource> })
    }

    fn should_create_async(&self) -> bool {
        true
    }
}

#[derive(Default)]
struct LiveQueue {
    chunks: VecDeque<(Box<[u8]>, usize)>,
    buffered_bytes: usize,
    finished: bool,
    error: Option<String>,
}

struct LiveHlsStream {
    queue: Arc<Mutex<LiveQueue>>,
    data_notify: Arc<Notify>,
    space_notify: Arc<Notify>,
    _stop_tx: watch::Sender<()>,
    waiter: Option<Pin<Box<dyn Future<Output = ()> + Send + Sync>>>,
}

impl AsyncRead for LiveHlsStream {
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
                let Ok(mut guard) = self.queue.lock() else {
                    return Poll::Ready(Err(io::Error::other("HLS live queue poisoned")));
                };

                let copied = guard.chunks.front_mut().map(|(chunk, offset)| {
                    let avail = chunk.len().saturating_sub(*offset);
                    let copy_len = avail.min(buf.remaining());
                    buf.put_slice(&chunk[*offset..*offset + copy_len]);
                    *offset += copy_len;
                    (copy_len, *offset, chunk.len())
                });

                if let Some((copy_len, offset, len)) = copied {
                    guard.buffered_bytes = guard.buffered_bytes.saturating_sub(copy_len);
                    if offset == len {
                        guard.chunks.pop_front();
                    }
                    (true, None, false, None)
                } else if let Some(err) = &guard.error {
                    (false, Some(err.clone()), false, None)
                } else if guard.finished {
                    (false, None, true, None)
                } else {
                    let mut fut = Box::pin(Arc::clone(&self.data_notify).notified_owned());
                    let pending = fut.as_mut().poll(cx).is_pending();
                    (false, None, false, pending.then_some(fut))
                }
            };

            if copied {
                self.space_notify.notify_one();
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

impl AsyncSeek for LiveHlsStream {
    fn start_seek(self: Pin<&mut Self>, _position: SeekFrom) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn poll_complete(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        Poll::Ready(Err(io::ErrorKind::Unsupported.into()))
    }
}

#[async_trait]
impl AsyncMediaSource for LiveHlsStream {
    fn is_seekable(&self) -> bool {
        false
    }

    async fn byte_len(&self) -> Option<u64> {
        None
    }
}

type Location = (String, Option<(u64, u64)>);

#[derive(Default)]
struct SeenSegments {
    locations: VecDeque<Location>,
    last_seq: Option<u64>,
}

impl SeenSegments {
    fn is_new(&self, seg: &Segment) -> bool {
        if let Some(seq) = seg.seq {
            return self.last_seq.is_none_or(|last| seq > last);
        }
        !self.locations.iter().any(|(url, range)| *url == seg.url && *range == seg.byte_range)
    }

    fn mark(&mut self, seg: &Segment) {
        if let Some(seq) = seg.seq {
            self.last_seq = Some(seq);
            return;
        }
        if self.locations.len() >= MAX_SEEN_URIS {
            self.locations.pop_front();
        }
        self.locations.push_back((seg.url.clone(), seg.byte_range));
    }
}

#[allow(clippy::too_many_arguments)]
async fn stream_live_segments(
    client: crate::outbound::MediaClient,
    headers: super::headers::Headers,
    media_url: Url,
    initial: MediaPlaylist,
    queue: Arc<Mutex<LiveQueue>>,
    data_notify: Arc<Notify>,
    space_notify: Arc<Notify>,
    mut stop_rx: watch::Receiver<()>,
) {
    let mut keys: HashMap<String, [u8; 16]> = HashMap::new();
    let mut seen = SeenSegments::default();
    let mut audio_pid: Option<u16> = None;
    let mut sent_audio = false;
    let mut sent_init: Option<Location> = None;
    let mut last_discontinuity = initial.discontinuity_seq;
    let mut stalled_polls = 0usize;
    let mut current_playlist = Some(initial);

    loop {
        if stop_rx.has_changed().is_err() {
            return;
        }

        let playlist = match current_playlist.take() {
            Some(pl) => pl,
            None => {
                let text = tokio::select! {
                    _ = stop_rx.changed() => return,
                    res = fetch_text(&client, media_url.as_str(), &headers) => res,
                };
                match text {
                    Ok((base, body)) => match parse_media_playlist(&base, &body) {
                        Ok(pl) => pl,
                        Err(err) => {
                            finish_with_error(&queue, &data_notify, err);
                            return;
                        }
                    },
                    Err(err) => {
                        stalled_polls += 1;
                        if stalled_polls > MAX_STALLED_POLLS {
                            finish_with_error(&queue, &data_notify, err);
                            return;
                        }
                        if sleep_or_stop(Duration::from_secs(1), &mut stop_rx).await {
                            return;
                        }
                        continue;
                    }
                }
            }
        };

        let mut pending: Vec<Segment> = Vec::new();
        let initial_pass = seen.last_seq.is_none() && seen.locations.is_empty();
        let mut skip = if initial_pass && !playlist.ended {
            playlist
                .segments
                .iter()
                .filter(|s| !s.is_init)
                .count()
                .saturating_sub(LIVE_INITIAL_SEGMENTS)
        } else {
            0
        };

        if playlist.discontinuity_seq != last_discontinuity {
            last_discontinuity = playlist.discontinuity_seq;
            audio_pid = None;
            sent_init = None;
        }

        let mut active_init = None;
        for seg in playlist.segments {
            if seg.is_init {
                active_init = Some(seg);
            } else if skip > 0 {
                seen.mark(&seg);
                skip -= 1;
            } else if seen.is_new(&seg) {
                if let Some(init) = active_init.take() {
                    let location = (init.url.clone(), init.byte_range);
                    if sent_init.as_ref() != Some(&location) {
                        sent_init = Some(location);
                        pending.push(init);
                    }
                }
                pending.push(seg);
            }
        }

        if pending.is_empty() {
            if playlist.ended {
                finish_stream(&queue, &data_notify);
                return;
            }
            stalled_polls += 1;
            if stalled_polls > MAX_STALLED_POLLS {
                finish_stream(&queue, &data_notify);
                return;
            }
            let wait = Duration::from_secs((playlist.target_duration_secs / 2).clamp(1, 4));
            if sleep_or_stop(wait, &mut stop_rx).await {
                return;
            }
            continue;
        }

        stalled_polls = 0;
        for seg in pending {
            if stop_rx.has_changed().is_err() {
                return;
            }
            if seg.discontinuity {
                audio_pid = None;
            }
            if let Some(seg_key) = &seg.key
                && !keys.contains_key(&seg_key.uri)
            {
                let key_res = tokio::select! {
                    _ = stop_rx.changed() => return,
                    res = super::playlist::fetch_key(&client, &seg_key.uri, &headers) => res,
                };
                match key_res {
                    Ok(raw) => {
                        let Ok(key) = <[u8; 16]>::try_from(raw.as_slice()) else {
                            finish_with_error(&queue, &data_notify, "HLS key is not 16 bytes");
                            return;
                        };
                        if keys.len() >= MAX_CACHED_KEYS {
                            keys.clear();
                        }
                        keys.insert(seg_key.uri.clone(), key);
                    }
                    Err(err) => {
                        finish_with_error(&queue, &data_notify, err.into_string());
                        return;
                    }
                }
            }

            let raw_res = tokio::select! {
                _ = stop_rx.changed() => return,
                res = fetch_bytes_status(&client, &seg.url, &headers, seg.byte_range) => res,
            };
            let mut bytes = match raw_res {
                Ok(b) => b,
                Err(err) if !seg.is_init && !playlist.ended && err.is_gone() => {
                    seen.mark(&seg);
                    continue;
                }
                Err(err) => {
                    finish_with_error(&queue, &data_notify, err.into_string());
                    return;
                }
            };
            if !seg.is_init {
                seen.mark(&seg);
            }
            if let Some(seg_key) = &seg.key
                && let Err(err) = decrypt_segment(&keys, seg_key, &mut bytes)
            {
                finish_with_error(&queue, &data_notify, err);
                return;
            }
            if !seg.is_init && is_mpeg_ts(&bytes) {
                let mut extracted = extract_ts_audio(&bytes, &mut audio_pid);
                if extracted.is_empty() && audio_pid.is_some() {
                    audio_pid = None;
                    extracted = extract_ts_audio(&bytes, &mut audio_pid);
                }
                bytes = extracted;
            } else if !seg.is_init && sent_audio {
                let trimmed = strip_id3v2(&bytes);
                if trimmed.len() != bytes.len() {
                    bytes = trimmed.to_vec();
                }
            }
            if bytes.is_empty() {
                continue;
            }
            if !seg.is_init {
                sent_audio = true;
            }
            if !push_bounded(&queue, &data_notify, &space_notify, &mut stop_rx, bytes).await {
                return;
            }
        }

        if playlist.ended {
            finish_stream(&queue, &data_notify);
            return;
        }
        let poll_wait = Duration::from_secs((playlist.target_duration_secs / 2).clamp(1, 3));
        if sleep_or_stop(poll_wait, &mut stop_rx).await {
            return;
        }
    }
}

async fn push_bounded(
    queue: &Arc<Mutex<LiveQueue>>,
    data_notify: &Arc<Notify>,
    space_notify: &Arc<Notify>,
    stop_rx: &mut watch::Receiver<()>,
    chunk: Vec<u8>,
) -> bool {
    if chunk.len() <= MAX_LIVE_BUFFER_BYTES {
        return push_part(queue, data_notify, space_notify, stop_rx, chunk.into_boxed_slice())
            .await;
    }
    for part in chunk.chunks(MAX_LIVE_BUFFER_BYTES) {
        if !push_part(queue, data_notify, space_notify, stop_rx, part.into()).await {
            return false;
        }
    }
    true
}

async fn push_part(
    queue: &Mutex<LiveQueue>,
    data_notify: &Notify,
    space_notify: &Notify,
    stop_rx: &mut watch::Receiver<()>,
    part: Box<[u8]>,
) -> bool {
    loop {
        {
            let Ok(mut guard) = queue.lock() else {
                return false;
            };
            if part.len() <= MAX_LIVE_BUFFER_BYTES - guard.buffered_bytes {
                guard.buffered_bytes += part.len();
                guard.chunks.push_back((part, 0));
                data_notify.notify_waiters();
                return true;
            }
        }
        tokio::select! {
            _ = stop_rx.changed() => return false,
            _ = space_notify.notified() => {}
        }
    }
}

async fn sleep_or_stop(duration: Duration, stop_rx: &mut watch::Receiver<()>) -> bool {
    tokio::select! {
        _ = stop_rx.changed() => true,
        () = tokio::time::sleep(duration) => false,
    }
}

fn finish_stream(queue: &Arc<Mutex<LiveQueue>>, notify: &Arc<Notify>) {
    if let Ok(mut guard) = queue.lock() {
        guard.finished = true;
        notify.notify_waiters();
    }
}

fn finish_with_error(queue: &Arc<Mutex<LiveQueue>>, notify: &Arc<Notify>, err: impl Into<String>) {
    if let Ok(mut guard) = queue.lock() {
        guard.error = Some(err.into());
        notify.notify_waiters();
    }
}

#[cfg(test)]
mod tests;
