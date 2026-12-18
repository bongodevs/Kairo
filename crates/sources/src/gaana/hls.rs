use std::collections::HashMap;
use std::future::Future;
use std::io::{self, SeekFrom};
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, ready};

use async_trait::async_trait;
use futures_util::future::join_all;
use reqwest::Url;
use songbird::input::core::io::MediaSource;
use songbird::input::{
    AsyncAdapterStream, AsyncMediaSource, AudioStream, AudioStreamError, Compose, Input,
};
use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};
use tokio::sync::{Notify, watch};

use super::model::{ORIGIN, ORIGIN_HOST, USER_AGENT, aes128_cbc_decrypt_in_place};

const PREFETCH_BATCH: usize = 6;
const STREAM_BUFFER_BYTES: usize = 256 * 1024;

pub(crate) struct GaanaHlsInput {
    client: reqwest::Client,
    url: String,
    segments: Option<Vec<Segment>>,
}

impl GaanaHlsInput {
    pub(crate) fn new(client: reqwest::Client, url: String) -> Self {
        Self { client, url, segments: None }
    }
}

impl From<GaanaHlsInput> for Input {
    fn from(val: GaanaHlsInput) -> Self {
        Self::Lazy(Box::new(val))
    }
}

#[async_trait]
impl Compose for GaanaHlsInput {
    fn create(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        Err(AudioStreamError::Unsupported)
    }

    async fn create_async(
        &mut self,
    ) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        let segments = match &self.segments {
            Some(cached) => cached.clone(),
            None => {
                let resolved = resolve_media_segments(&self.client, &self.url)
                    .await
                    .map_err(|err| AudioStreamError::Fail(err.into()))?;
                if resolved.is_empty() {
                    return Err(AudioStreamError::Fail(
                        "Gaana HLS playlist contained no segments".into(),
                    ));
                }
                self.segments = Some(resolved.clone());
                resolved
            }
        };

        let store = Arc::new(Mutex::new(SegmentStore::default()));
        let notify = Arc::new(Notify::new());
        let (stop_tx, stop_rx) = watch::channel(());

        let client = self.client.clone();
        let worker_store = Arc::clone(&store);
        let worker_notify = Arc::clone(&notify);
        tokio::spawn(async move {
            prefetch_segments(client, segments, worker_store, worker_notify, stop_rx).await;
        });

        let media = GaanaHlsStream { store, notify, _stop_tx: stop_tx, pos: 0, waiter: None };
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

struct GaanaHlsStream {
    store: Arc<Mutex<SegmentStore>>,
    notify: Arc<Notify>,
    _stop_tx: watch::Sender<()>,
    pos: u64,
    waiter: Option<Pin<Box<dyn Future<Output = ()> + Send + Sync>>>,
}

impl AsyncRead for GaanaHlsStream {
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
                    return Poll::Ready(Err(io::Error::other("Gaana HLS store poisoned")));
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

impl AsyncSeek for GaanaHlsStream {
    fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        let target: i128 = match position {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(d) => i128::from(self.pos) + i128::from(d),
            SeekFrom::End(d) => {
                let guard =
                    self.store.lock().map_err(|_| io::Error::other("Gaana HLS store poisoned"))?;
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
impl AsyncMediaSource for GaanaHlsStream {
    fn is_seekable(&self) -> bool {
        true
    }

    async fn byte_len(&self) -> Option<u64> {
        self.store.lock().ok().filter(|s| s.finished).map(|s| s.total_len)
    }
}

#[derive(Clone)]
struct Segment {
    url: String,
    is_init: bool,
    key: Option<SegmentKey>,
}

#[derive(Clone)]
struct SegmentKey {
    uri: String,
    iv: [u8; 16],
}

async fn prefetch_segments(
    client: reqwest::Client,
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
                    res = fetch_bytes(&client, &seg_key.uri) => res,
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
                        finish_with_error(&store, &notify, err);
                        return;
                    }
                }
            }
        }

        let fetches = batch.iter().map(|seg| fetch_bytes(&client, &seg.url));
        let downloaded = tokio::select! {
            _ = stop_rx.changed() => return,
            results = join_all(fetches) => results,
        };

        let mut appended = Vec::with_capacity(batch.len());
        for (seg, raw_res) in batch.iter().zip(downloaded) {
            let mut bytes = match raw_res {
                Ok(b) => b,
                Err(err) => {
                    finish_with_error(&store, &notify, err);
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

fn decrypt_segment(
    keys: &HashMap<String, [u8; 16]>,
    seg_key: &SegmentKey,
    bytes: &mut Vec<u8>,
) -> Result<(), String> {
    let key = keys.get(&seg_key.uri).ok_or_else(|| String::from("missing HLS segment key"))?;
    if bytes.is_empty() || !bytes.len().is_multiple_of(16) {
        return Err(String::from("AES-128 HLS segment is not block-aligned"));
    }
    aes128_cbc_decrypt_in_place(key, &seg_key.iv, bytes);
    let pad = usize::from(*bytes.last().ok_or("empty decrypted HLS segment")?);
    if (1..=16).contains(&pad) && bytes[bytes.len() - pad..].iter().all(|&b| usize::from(b) == pad)
    {
        bytes.truncate(bytes.len() - pad);
    }
    Ok(())
}

async fn resolve_media_segments(
    client: &reqwest::Client,
    playlist_url: &str,
) -> Result<Vec<Segment>, String> {
    let body = fetch_text(client, playlist_url).await?;
    let base = Url::parse(playlist_url).map_err(|e| format!("invalid Gaana HLS URL: {e}"))?;

    if body.contains("#EXT-X-STREAM-INF") {
        let variant_rel = best_variant_uri(&body)
            .ok_or_else(|| String::from("Gaana master playlist missing variant URL"))?;
        let variant_url =
            base.join(variant_rel).map_err(|e| format!("invalid Gaana variant URL: {e}"))?;
        let media_body = fetch_text(client, variant_url.as_str()).await?;
        return parse_media_playlist(&variant_url, &media_body);
    }

    parse_media_playlist(&base, &body)
}

fn best_variant_uri(master: &str) -> Option<&str> {
    let mut best: Option<(u64, &str)> = None;
    let mut pending_bw: Option<u64> = None;

    for raw in master.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            pending_bw = parse_bandwidth(attrs).or(Some(0));
        } else if !line.starts_with('#') {
            if let Some(bw) = pending_bw.take() {
                if best.is_none_or(|(best_bw, _)| bw > best_bw) {
                    best = Some((bw, line));
                }
            } else if best.is_none() {
                best = Some((0, line));
            }
        }
    }
    best.map(|(_, uri)| uri)
}

fn parse_bandwidth(attrs: &str) -> Option<u64> {
    let after = attrs.split("BANDWIDTH=").nth(1)?;
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

fn parse_media_playlist(base: &Url, body: &str) -> Result<Vec<Segment>, String> {
    let mut out = Vec::new();
    let mut media_seq: u64 = 0;
    let mut seg_index: u64 = 0;
    let mut active_key: Option<(String, Option<[u8; 16]>)> = None;

    for raw in body.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(val) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            if let Ok(seq) = val.trim().parse::<u64>() {
                media_seq = seq;
            }
            continue;
        }
        if let Some(attrs) = line.strip_prefix("#EXT-X-MAP:") {
            if let Some(uri) = extract_quoted_attr(attrs, "URI") {
                let url = base.join(uri).map_err(|e| format!("invalid HLS map URI: {e}"))?;
                out.push(Segment { url: url.into(), is_init: true, key: None });
            }
            continue;
        }
        if let Some(attrs) = line.strip_prefix("#EXT-X-KEY:") {
            if attrs.contains("METHOD=NONE") {
                active_key = None;
            } else if attrs.contains("METHOD=AES-128")
                && let Some(uri) = extract_quoted_attr(attrs, "URI")
            {
                let resolved: String =
                    base.join(uri).map_err(|e| format!("invalid HLS key URI: {e}"))?.into();
                let explicit_iv = extract_hex_iv(attrs);
                active_key = Some((resolved, explicit_iv));
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }

        let url = base.join(line).map_err(|e| format!("invalid HLS segment URL: {e}"))?;
        let key = active_key.as_ref().map(|(uri, explicit_iv)| SegmentKey {
            uri: uri.clone(),
            iv: explicit_iv.unwrap_or_else(|| {
                let mut bytes = [0u8; 16];
                bytes[8..].copy_from_slice(&(media_seq + seg_index).to_be_bytes());
                bytes
            }),
        });
        out.push(Segment { url: url.into(), is_init: false, key });
        seg_index += 1;
    }

    Ok(out)
}

fn extract_quoted_attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let key = format!("{name}=\"");
    let after = attrs.split_once(&key)?.1;
    after.split_once('"').map(|(val, _)| val)
}

fn extract_hex_iv(attrs: &str) -> Option<[u8; 16]> {
    let after = attrs.split("IV=").nth(1)?;
    let hex = after.trim_start_matches("0x").trim_start_matches("0X");
    let hex_part: String = hex.chars().take_while(char::is_ascii_hexdigit).collect();
    if hex_part.is_empty() || hex_part.len() > 32 {
        return None;
    }
    let padded = format!("{hex_part:0>32}");
    let mut out = [0u8; 16];
    for (idx, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&padded[idx * 2..idx * 2 + 2], 16).ok()?;
    }
    Some(out)
}

fn is_mpeg_ts(bytes: &[u8]) -> bool {
    bytes.len() >= 188 && bytes[0] == 0x47 && (bytes.len() == 188 || bytes[188] == 0x47)
}

/// Extracts elementary audio frames (ADTS AAC / MP3) from 188-byte MPEG-TS packets.
fn extract_ts_audio(bytes: &[u8], audio_pid: &mut Option<u16>) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    for pkt in bytes.as_chunks::<188>().0 {
        if pkt[0] != 0x47 {
            continue;
        }
        let pid = ((u16::from(pkt[1]) & 0x1F) << 8) | u16::from(pkt[2]);
        let pusi = (pkt[1] & 0x40) != 0;
        let afc = (pkt[3] >> 4) & 0x03;
        if (afc & 0x01) == 0 {
            continue;
        }
        let mut offset = 4usize;
        if (afc & 0x02) != 0 {
            offset += 1 + usize::from(pkt[4]);
        }
        if offset >= 188 {
            continue;
        }
        let payload = &pkt[offset..];
        if pusi && payload.len() >= 9 && payload[..3] == [0x00, 0x00, 0x01] {
            let stream_id = payload[3];
            if (0xC0..=0xDF).contains(&stream_id) {
                *audio_pid = Some(pid);
                let header_len = 9 + usize::from(payload[8]);
                if header_len < payload.len() {
                    out.extend_from_slice(&payload[header_len..]);
                }
            }
        } else if Some(pid) == *audio_pid {
            out.extend_from_slice(payload);
        }
    }
    out
}

async fn fetch_text(client: &reqwest::Client, url: &str) -> Result<String, String> {
    let res = gaana_get(client, url).await?;
    res.text().await.map_err(|e| format!("Gaana HLS body error: {e}"))
}

async fn fetch_bytes(client: &reqwest::Client, url: &str) -> Result<Vec<u8>, String> {
    let res = gaana_get(client, url).await?;
    res.bytes().await.map(|b| b.to_vec()).map_err(|e| format!("Gaana segment read error: {e}"))
}

async fn gaana_get(client: &reqwest::Client, url: &str) -> Result<reqwest::Response, String> {
    let res = client
        .get(url)
        .header("User-Agent", USER_AGENT)
        .header("Origin", ORIGIN_HOST)
        .header("Referer", ORIGIN)
        .send()
        .await
        .map_err(|e| format!("Gaana HLS request failed: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("Gaana HLS returned HTTP {}", res.status()));
    }
    Ok(res)
}
