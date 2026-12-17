use std::collections::HashMap;
use std::io::{self, Cursor};
use std::pin::Pin;
use std::task::{Context, Poll, ready};

use async_trait::async_trait;
use reqwest::Url;
use songbird::input::core::io::MediaSource;
use songbird::input::{
    AsyncAdapterStream, AsyncReadOnlySource, AudioStream, AudioStreamError, Compose, Input,
};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::mpsc;

use super::model::{ORIGIN, ORIGIN_HOST, USER_AGENT, aes128_cbc_decrypt_in_place};

const SEGMENT_QUEUE_CAP: usize = 2;
const STREAM_BUFFER_BYTES: usize = 64 * 1024;

pub(crate) struct GaanaHlsInput {
    client: reqwest::Client,
    url: String,
}

impl GaanaHlsInput {
    pub(crate) fn new(client: reqwest::Client, url: String) -> Self {
        Self { client, url }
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
        let segments = resolve_media_segments(&self.client, &self.url)
            .await
            .map_err(|err| AudioStreamError::Fail(err.into()))?;
        if segments.is_empty() {
            return Err(AudioStreamError::Fail("Gaana HLS playlist contained no segments".into()));
        }

        let (tx, rx) = mpsc::channel::<io::Result<Vec<u8>>>(SEGMENT_QUEUE_CAP);
        let client = self.client.clone();
        tokio::spawn(async move {
            stream_segments(client, segments, tx).await;
        });

        let reader = ChannelReader { rx, current: Cursor::new(Vec::new()) };
        let source = AsyncReadOnlySource::new(reader);
        let stream = AsyncAdapterStream::new(Box::new(source), STREAM_BUFFER_BYTES);
        Ok(AudioStream { input: Box::new(stream) as Box<dyn MediaSource> })
    }

    fn should_create_async(&self) -> bool {
        true
    }
}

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

async fn stream_segments(
    client: reqwest::Client,
    segments: Vec<Segment>,
    tx: mpsc::Sender<io::Result<Vec<u8>>>,
) {
    let mut keys: HashMap<String, [u8; 16]> = HashMap::new();
    let mut audio_pid: Option<u16> = None;

    for seg in segments {
        if tx.is_closed() {
            return;
        }
        let payload = tokio::select! {
            () = tx.closed() => return,
            res = download_segment(&client, &seg, &mut keys, &mut audio_pid) => res,
        };
        match payload {
            Ok(bytes) if !bytes.is_empty() => {
                if tx.send(Ok(bytes)).await.is_err() {
                    return;
                }
            }
            Ok(_) => {}
            Err(err) => {
                let _ = tx.send(Err(io::Error::other(err))).await;
                return;
            }
        }
    }
}

async fn download_segment(
    client: &reqwest::Client,
    seg: &Segment,
    keys: &mut HashMap<String, [u8; 16]>,
    audio_pid: &mut Option<u16>,
) -> Result<Vec<u8>, String> {
    let mut bytes = fetch_bytes(client, &seg.url).await?;
    if let Some(seg_key) = &seg.key {
        let key = if let Some(&cached) = keys.get(&seg_key.uri) {
            cached
        } else {
            let raw = fetch_bytes(client, &seg_key.uri).await?;
            let key: [u8; 16] =
                raw.as_slice().try_into().map_err(|_| String::from("HLS key is not 16 bytes"))?;
            keys.insert(seg_key.uri.clone(), key);
            key
        };
        if bytes.is_empty() || !bytes.len().is_multiple_of(16) {
            return Err(String::from("AES-128 HLS segment is not block-aligned"));
        }
        aes128_cbc_decrypt_in_place(&key, &seg_key.iv, &mut bytes);
        let pad = usize::from(*bytes.last().ok_or("empty decrypted HLS segment")?);
        if (1..=16).contains(&pad)
            && bytes[bytes.len() - pad..].iter().all(|&b| usize::from(b) == pad)
        {
            bytes.truncate(bytes.len() - pad);
        }
    }

    if !seg.is_init && is_mpeg_ts(&bytes) {
        return Ok(extract_ts_audio(&bytes, audio_pid));
    }
    Ok(bytes)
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

struct ChannelReader {
    rx: mpsc::Receiver<io::Result<Vec<u8>>>,
    current: Cursor<Vec<u8>>,
}

impl AsyncRead for ChannelReader {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            let pos = usize::try_from(self.current.position()).unwrap_or(usize::MAX);
            let slice = self.current.get_ref();
            if pos < slice.len() {
                let n = (slice.len() - pos).min(buf.remaining());
                buf.put_slice(&slice[pos..pos + n]);
                self.current.set_position(u64::try_from(pos + n).unwrap_or(u64::MAX));
                return Poll::Ready(Ok(()));
            }
            match ready!(self.rx.poll_recv(cx)) {
                Some(Ok(next)) => {
                    if !next.is_empty() {
                        self.current = Cursor::new(next);
                    }
                }
                Some(Err(err)) => return Poll::Ready(Err(err)),
                None => return Poll::Ready(Ok(())),
            }
        }
    }
}
