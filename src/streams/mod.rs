use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use kairo_core::track::Track;
use kairo_core::track::codec::{TrackCodecs, decode};
use kairo_sources::{LoadOutcome, SourceRegistry};
use rubato::{FftFixedOut, Resampler as _};
use songbird::driver::opus::{Application, Channels as OpusChannels, Encoder};
use songbird::input::codecs::{get_codec_registry, get_probe};
use songbird::input::core::audio::{AudioBufferRef, SampleBuffer};
use songbird::input::core::errors::Error as SymphoniaError;
use tokio::runtime::Handle;
use tokio::sync::mpsc;

use crate::telemetry::metrics::AppMetrics;
use crate::utils::locked;

mod webm;
use webm::{cluster as webm_cluster, header as webm_header};

const SAMPLE_RATE: u32 = 48_000;
const FRAME_SAMPLES: usize = 960; // 20 ms stereo
const FRAME_INTERLEAVED: usize = FRAME_SAMPLES * 2;
const CONSUMER_QUEUE: usize = 96; // ~1.9 s of 20 ms frames
const STREAM_TTL_MS: u64 = 60 * 60 * 1000;
/// Each stream decodes and encodes on its own thread.
const MAX_STREAMS: usize = 32;
/// A stream nobody ever listened to, or whose listeners all left, is dropped after this.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const UNCLAIMED_TIMEOUT: Duration = Duration::from_secs(60);
const OPUS_MAX_PACKET: usize = 4_000;
const PREBUFFER_FRAMES: u64 = 10; // 200 ms burst so clients can absorb network jitter

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

fn random_hex(bytes: usize) -> Option<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).ok()?;
    let mut out = String::with_capacity(bytes * 2);
    for b in buf {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    Some(out)
}

#[derive(Debug, Clone)]
pub(crate) struct StreamDescriptor {
    pub(crate) id: String,
    pub(crate) url: String,
    pub(crate) format: &'static str,
    pub(crate) expires_at: u64,
}

impl StreamDescriptor {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "url": self.url,
            "format": self.format,
            "expiresAt": self.expires_at,
        })
    }
}

#[derive(Debug)]
pub(crate) struct StreamError {
    pub(crate) status: u16,
    pub(crate) message: String,
}

impl StreamError {
    fn not_found(message: impl Into<String>) -> Self {
        Self { status: 404, message: message.into() }
    }
    fn bad_request(message: impl Into<String>) -> Self {
        Self { status: 400, message: message.into() }
    }
    fn busy(message: impl Into<String>) -> Self {
        Self { status: 429, message: message.into() }
    }
    fn gone(message: impl Into<String>) -> Self {
        Self { status: 410, message: message.into() }
    }
    fn internal(message: impl Into<String>) -> Self {
        Self { status: 500, message: message.into() }
    }
}

impl std::fmt::Display for StreamError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

struct Consumer {
    tx: mpsc::Sender<Vec<u8>>,
    sent_header: bool,
}

struct StreamShared {
    header: Vec<u8>,
    consumers: Mutex<Vec<Consumer>>,
    /// Signalled when a consumer arrives or the stream closes.
    wake: Condvar,
    cancelled: AtomicBool,
    ended: AtomicBool,
    started: AtomicBool,
    expires_at: u64,
}

impl StreamShared {
    fn broadcast(&self, metrics: &AppMetrics, chunk: &[u8]) {
        let mut consumers = locked(&self.consumers);
        consumers.retain_mut(|consumer| {
            if !consumer.sent_header {
                match consumer.tx.try_send(self.header.clone()) {
                    Ok(()) => consumer.sent_header = true,
                    Err(mpsc::error::TrySendError::Full(_)) => {
                        metrics.record_stream_backpressure();
                        metrics.record_stream_dropped();
                        return false;
                    }
                    Err(mpsc::error::TrySendError::Closed(_)) => {
                        metrics.record_stream_dropped();
                        return false;
                    }
                }
            }
            match consumer.tx.try_send(chunk.to_vec()) {
                Ok(()) => true,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    metrics.record_stream_backpressure();
                    metrics.record_stream_dropped();
                    false
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    metrics.record_stream_dropped();
                    false
                }
            }
        });
    }

    fn close(&self) {
        self.ended.store(true, Ordering::Release);
        locked(&self.consumers).clear();
        self.wake.notify_all();
    }
}

struct StreamEntry {
    id: String,
    token: String,
    title: String,
    expires_at: u64,
    created: Instant,
    track: Track,
    shared: Arc<StreamShared>,
}

impl StreamEntry {
    fn descriptor(&self, public_base: Option<&str>) -> StreamDescriptor {
        let path = format!("/v4/streams/{}/audio?token={}", self.id, self.token);
        let url = match public_base.map(str::trim).filter(|b| !b.is_empty()) {
            Some(base) => format!("{}{}", base.trim_end_matches('/'), path),
            None => path,
        };
        StreamDescriptor {
            id: self.id.clone(),
            url,
            format: "webm/opus",
            expires_at: self.expires_at,
        }
    }
}

pub(crate) struct MediaStreamService {
    entries: Mutex<HashMap<String, Arc<StreamEntry>>>,
    sources: Arc<SourceRegistry>,
    codecs: Arc<TrackCodecs>,
    metrics: Arc<AppMetrics>,
    handle: Option<Handle>,
}

impl MediaStreamService {
    pub(crate) fn new(
        sources: Arc<SourceRegistry>,
        codecs: Arc<TrackCodecs>,
        metrics: Arc<AppMetrics>,
        handle: Option<Handle>,
    ) -> Self {
        Self { entries: Mutex::new(HashMap::new()), sources, codecs, metrics, handle }
    }

    pub(crate) fn active_count(&self) -> usize {
        locked(&self.entries).len()
    }

    pub(crate) async fn resolve_track(
        &self,
        encoded: Option<&str>,
        identifier: Option<&str>,
    ) -> Result<Track, StreamError> {
        if let Some(encoded) = encoded.map(str::trim).filter(|v| !v.is_empty()) {
            return match decode(encoded, &self.codecs) {
                Ok(kairo_core::track::codec::DecodeTrack::Track(track)) => Ok(track),
                Ok(kairo_core::track::codec::DecodeTrack::UnsupportedVersion { .. }) => {
                    Err(StreamError::bad_request("Unsupported track version"))
                }
                Ok(_) => Err(StreamError::bad_request("Unsupported encoded track")),
                Err(_) => Err(StreamError::bad_request("Invalid encoded track")),
            };
        }
        let Some(identifier) = identifier.map(str::trim).filter(|v| !v.is_empty()) else {
            return Err(StreamError::bad_request("encodedTrack or identifier is required"));
        };
        match self.sources.load(identifier).await {
            LoadOutcome::Track(track) => Ok(track),
            LoadOutcome::Search(mut list) if !list.is_empty() => Ok(list.remove(0)),
            LoadOutcome::Playlist(playlist) if !playlist.tracks().is_empty() => {
                Ok(playlist.tracks()[0].make_clone())
            }
            LoadOutcome::Search(_) | LoadOutcome::Playlist(_) | LoadOutcome::Empty => {
                Err(StreamError::bad_request("No track found"))
            }
            LoadOutcome::Error { message, .. } => Err(StreamError::bad_request(message)),
        }
    }

    pub(crate) async fn create_from_request(
        self: &Arc<Self>,
        encoded: Option<&str>,
        identifier: Option<&str>,
        public_base: Option<&str>,
    ) -> Result<StreamDescriptor, StreamError> {
        let track = self.resolve_track(encoded, identifier).await?;
        self.create_from_track(track, public_base)
    }

    pub(crate) fn create_from_track(
        self: &Arc<Self>,
        track: Track,
        public_base: Option<&str>,
    ) -> Result<StreamDescriptor, StreamError> {
        let id = random_hex(12).ok_or_else(|| StreamError::internal("rng failure"))?;
        let token = random_hex(24).ok_or_else(|| StreamError::internal("rng failure"))?;
        let now = now_millis();
        let expires_at = now.saturating_add(STREAM_TTL_MS);
        let title = track.info().map(|i| i.title.clone()).unwrap_or_default();
        let header = webm_header();
        let shared = Arc::new(StreamShared {
            header,
            consumers: Mutex::new(Vec::new()),
            wake: Condvar::new(),
            cancelled: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            started: AtomicBool::new(false),
            expires_at,
        });
        let entry = Arc::new(StreamEntry {
            id: id.clone(),
            token,
            title,
            expires_at,
            created: Instant::now(),
            track,
            shared,
        });
        let mut entries = locked(&self.entries);
        if entries.len() >= MAX_STREAMS {
            return Err(StreamError::busy("Too many active streams"));
        }
        entries.insert(id, Arc::clone(&entry));
        self.metrics.record_stream_created();
        Ok(entry.descriptor(public_base))
    }

    /// Starts the producer thread; called once, by the first consumer.
    fn start(self: &Arc<Self>, entry: Arc<StreamEntry>) -> Result<(), StreamError> {
        let service = Arc::downgrade(self);
        let sources = Arc::clone(&self.sources);
        let metrics = Arc::clone(&self.metrics);
        let handle = self.handle.clone().or_else(|| Handle::try_current().ok());
        let id = entry.id.clone();
        std::thread::Builder::new()
            .name(format!("kairo-stream-{id}"))
            .spawn(move || {
                match run_stream(&entry, sources, metrics, handle) {
                    Ok(()) => tracing::info!(stream = %entry.id, "media stream finished"),
                    Err(err) => {
                        tracing::warn!(stream = %entry.id, %err, "media stream stopped");
                    }
                }
                entry.shared.close();
                if let Some(service) = service.upgrade() {
                    locked(&service.entries).remove(&entry.id);
                }
            })
            .map(drop)
            .map_err(|err| {
                self.delete(&id);
                StreamError::internal(format!("failed to spawn stream thread: {err}"))
            })
    }

    pub(crate) fn subscribe(
        self: &Arc<Self>,
        id: &str,
        token: &str,
    ) -> Result<(mpsc::Receiver<Vec<u8>>, u64), StreamError> {
        let entry = {
            let entries = locked(&self.entries);
            entries.get(id).cloned()
        };
        let Some(entry) = entry else {
            return Err(StreamError::not_found("Stream not found"));
        };
        if entry.expires_at <= now_millis() {
            return Err(StreamError::gone("Stream expired"));
        }
        if !constant_time_eq(entry.token.as_bytes(), token.as_bytes()) {
            return Err(StreamError { status: 401, message: String::from("Invalid stream token") });
        }
        if entry.shared.cancelled.load(Ordering::Acquire) {
            return Err(StreamError::gone("Stream closed"));
        }
        if entry.shared.ended.load(Ordering::Acquire) {
            return Err(StreamError::gone("Stream ended"));
        }
        let (tx, rx) = mpsc::channel(CONSUMER_QUEUE);
        locked(&entry.shared.consumers).push(Consumer { tx, sent_header: false });
        entry.shared.wake.notify_all();
        let expires_at = entry.expires_at;
        if !entry.shared.started.swap(true, Ordering::AcqRel) {
            self.start(entry)?;
        }
        Ok((rx, expires_at))
    }

    pub(crate) fn delete(&self, id: &str) -> bool {
        let entry = locked(&self.entries).remove(id);
        if let Some(entry) = entry {
            entry.shared.cancelled.store(true, Ordering::Release);
            entry.shared.close();
            true
        } else {
            false
        }
    }

    pub(crate) fn get_descriptor(
        &self,
        id: &str,
        public_base: Option<&str>,
    ) -> Option<StreamDescriptor> {
        locked(&self.entries).get(id).map(|entry| entry.descriptor(public_base))
    }

    pub(crate) fn list_json(&self) -> Vec<serde_json::Value> {
        locked(&self.entries)
            .values()
            .map(|entry| {
                serde_json::json!({
                    "id": entry.id,
                    "title": entry.title,
                    "expiresAt": entry.expires_at,
                    "ended": entry.shared.ended.load(Ordering::Acquire),
                })
            })
            .collect()
    }

    pub(crate) fn cleanup_expired(&self) {
        let now = now_millis();
        locked(&self.entries).retain(|_, entry| {
            let unclaimed = !entry.shared.started.load(Ordering::Acquire)
                && entry.created.elapsed() >= UNCLAIMED_TIMEOUT;
            if entry.expires_at <= now || unclaimed || entry.shared.ended.load(Ordering::Acquire) {
                entry.shared.cancelled.store(true, Ordering::Release);
                entry.shared.close();
                false
            } else {
                true
            }
        });
    }

    pub(crate) fn shutdown(&self) {
        let mut entries = locked(&self.entries);
        for (_, entry) in entries.drain() {
            entry.shared.cancelled.store(true, Ordering::Release);
            entry.shared.close();
        }
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

#[derive(Debug, PartialEq)]
enum Wait {
    Ready,
    /// A consumer is there again, but only after a pause: pacing must restart.
    Resumed,
    Stop,
}

/// Blocks until someone is listening, without polling.
fn wait_for_consumer(shared: &StreamShared) -> Wait {
    let mut consumers = locked(&shared.consumers);
    let mut idle_since: Option<Instant> = None;
    loop {
        if shared.cancelled.load(Ordering::Acquire) || shared.ended.load(Ordering::Acquire) {
            return Wait::Stop;
        }
        let ttl = Duration::from_millis(shared.expires_at.saturating_sub(now_millis()));
        if ttl.is_zero() {
            return Wait::Stop;
        }
        if !consumers.is_empty() {
            return if idle_since.is_some() { Wait::Resumed } else { Wait::Ready };
        }
        let idle = idle_since.get_or_insert_with(Instant::now).elapsed();
        if idle >= IDLE_TIMEOUT {
            return Wait::Stop;
        }
        consumers = shared
            .wake
            .wait_timeout(consumers, ttl.min(IDLE_TIMEOUT - idle))
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0;
    }
}

/// Real-time pacing with a short leading burst for the consumer's jitter buffer.
struct Pacer {
    start: Instant,
    frames: u64,
}

impl Pacer {
    fn new() -> Self {
        Self { start: Instant::now(), frames: 0 }
    }

    /// Counts one sent frame and returns when the next one is due, if not at once.
    fn advance(&mut self) -> Option<Instant> {
        self.frames = self.frames.saturating_add(1);
        let paced = self.frames.checked_sub(PREBUFFER_FRAMES).filter(|&n| n > 0)?;
        Some(self.start + Duration::from_millis(paced.saturating_mul(20)))
    }
}

fn run_stream(
    entry: &StreamEntry,
    sources: Arc<SourceRegistry>,
    metrics: Arc<AppMetrics>,
    handle: Option<Handle>,
) -> Result<(), String> {
    let shared = &entry.shared;
    if wait_for_consumer(shared) == Wait::Stop {
        return Ok(());
    }
    let open_fut = sources.open_input(&entry.track);
    let input = match handle.as_ref() {
        Some(handle) => handle.block_on(open_fut),
        None => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|err| err.to_string())?;
            runtime.block_on(open_fut)
        }
    }?;
    let parsed_fut = input.make_playable_async(get_codec_registry(), get_probe());
    let mut input = match handle.as_ref() {
        Some(handle) => handle.block_on(parsed_fut),
        None => {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|err| err.to_string())?;
            runtime.block_on(parsed_fut)
        }
    }
    .map_err(|err| format!("open input: {err}"))?;

    let mut encoder = Encoder::new(SAMPLE_RATE, OpusChannels::Stereo, Application::Audio)
        .map_err(|err| format!("opus encoder: {err}"))?;
    let _ = encoder.set_bitrate(songbird::driver::opus::Bitrate::Auto);

    let mut parser = Parser::new();
    let mut pcm_acc: Vec<f32> = Vec::with_capacity(FRAME_INTERLEAVED * 2);
    let mut frame_index: u64 = 0;
    // Opening the input took a while; pace from the first frame, not from here.
    let mut pacer: Option<Pacer> = None;
    let Some(parsed) = input.parsed_mut() else {
        return Err(String::from("input is not parsed"));
    };

    let mut opus_out = vec![0u8; OPUS_MAX_PACKET];
    loop {
        match wait_for_consumer(shared) {
            Wait::Ready => {}
            Wait::Resumed => pacer = None,
            Wait::Stop => return Ok(()),
        }
        let packet_result = parsed.format.next_packet();
        let mut eof = false;
        match packet_result {
            Ok(packet) => {
                if packet.track_id() != parsed.track_id {
                    continue;
                }
                match parsed.decoder.decode(&packet) {
                    Ok(decoded) => {
                        parser.decode_buffer(decoded, &mut pcm_acc)?;
                    }
                    Err(SymphoniaError::ResetRequired) => {
                        parsed.decoder.reset();
                        continue;
                    }
                    Err(err) => return Err(format!("decode: {err}")),
                }
            }
            Err(SymphoniaError::IoError(err))
                if err.kind() == std::io::ErrorKind::UnexpectedEof =>
            {
                eof = true;
            }
            Err(SymphoniaError::ResetRequired) => {
                parsed.decoder.reset();
                continue;
            }
            Err(err) => return Err(format!("packet: {err}")),
        }
        if eof {
            parser.flush(&mut pcm_acc)?;
        }
        loop {
            let take = pcm_acc.len().min(FRAME_INTERLEAVED);
            if eof {
                if take == 0 {
                    break;
                }
                if take < FRAME_INTERLEAVED {
                    pcm_acc.resize(FRAME_INTERLEAVED, 0.0);
                }
            } else if pcm_acc.len() < FRAME_INTERLEAVED {
                break;
            }
            let frame: Vec<f32> = pcm_acc.drain(..FRAME_INTERLEAVED).collect();
            let len = encoder
                .encode_float(&frame, &mut opus_out)
                .map_err(|err| format!("opus encode: {err}"))?;
            let cluster = webm_cluster(frame_index.saturating_mul(20), &opus_out[..len]);
            let pace = pacer.get_or_insert_with(Pacer::new);
            shared.broadcast(&metrics, &cluster);
            metrics.record_stream_frame();
            frame_index = frame_index.saturating_add(1);
            if let Some(wait) =
                pace.advance().and_then(|due| due.checked_duration_since(Instant::now()))
            {
                std::thread::sleep(wait);
            }
        }
        if eof {
            break;
        }
    }
    Ok(())
}

struct Parser {
    resampler: Option<Resampler>,
    pending: [Vec<f32>; 2],
    total_input_frames: u64,
    emitted_frames: u64,
}

struct Resampler {
    inner: FftFixedOut<f32>,
    in_rate: u32,
    out: Vec<Vec<f32>>,
}

impl Parser {
    fn new() -> Self {
        Self {
            resampler: None,
            pending: [Vec::new(), Vec::new()],
            total_input_frames: 0,
            emitted_frames: 0,
        }
    }

    fn decode_buffer(
        &mut self,
        decoded: AudioBufferRef<'_>,
        out: &mut Vec<f32>,
    ) -> Result<(), String> {
        let spec = *decoded.spec();
        let frames = decoded.frames();
        if frames == 0 {
            return Ok(());
        }
        let mut buffer = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        buffer.copy_interleaved_ref(decoded);
        let samples = buffer.samples();
        let channels = spec.channels.count().max(1);
        let in_rate = spec.rate;
        if in_rate == SAMPLE_RATE {
            for i in 0..frames {
                let base = i * channels;
                let left = samples[base];
                let right = if channels > 1 { samples[base + 1] } else { left };
                out.push(left);
                out.push(right);
            }
            self.total_input_frames = self.total_input_frames.saturating_add(frames as u64);
            return Ok(());
        }
        if self.resampler.is_none() {
            let inner =
                FftFixedOut::new(in_rate as usize, SAMPLE_RATE as usize, FRAME_SAMPLES, 2, 2)
                    .map_err(|err| format!("resampler: {err}"))?;
            let out_buf = inner.output_buffer_allocate(true);
            self.resampler = Some(Resampler { inner, in_rate, out: out_buf });
        }
        for i in 0..frames {
            let base = i * channels;
            let left = samples[base];
            let right = if channels > 1 { samples[base + 1] } else { left };
            self.pending[0].push(left);
            self.pending[1].push(right);
        }
        self.total_input_frames = self.total_input_frames.saturating_add(frames as u64);
        self.pump(out, false)
    }

    fn pump(&mut self, out: &mut Vec<f32>, flush: bool) -> Result<(), String> {
        let Some(resampler) = self.resampler.as_mut() else {
            return Ok(());
        };
        loop {
            let needed = resampler.inner.input_frames_next();
            let available = self.pending[0].len();
            if available < needed {
                if !flush {
                    break;
                }
                let pad = needed - available;
                self.pending[0].extend(std::iter::repeat_n(0.0, pad));
                self.pending[1].extend(std::iter::repeat_n(0.0, pad));
            }
            let left: Vec<f32> = self.pending[0].drain(..needed).collect();
            let right: Vec<f32> = self.pending[1].drain(..needed).collect();
            let input = [left.as_slice(), right.as_slice()];
            resampler
                .inner
                .process_into_buffer(&input, &mut resampler.out, None)
                .map_err(|err| format!("resample: {err}"))?;
            let frames = resampler.out[0].len();
            let target = if flush {
                (self.total_input_frames as u128 * SAMPLE_RATE as u128)
                    .div_ceil(resampler.in_rate as u128) as u64
            } else {
                u64::MAX
            };
            for i in 0..frames {
                if self.emitted_frames >= target {
                    break;
                }
                out.push(resampler.out[0][i]);
                out.push(resampler.out[1][i]);
                self.emitted_frames = self.emitted_frames.saturating_add(1);
            }
            if flush && (self.emitted_frames >= target || available < needed) {
                break;
            }
        }
        Ok(())
    }

    fn flush(&mut self, out: &mut Vec<f32>) -> Result<(), String> {
        if self.resampler.is_some() {
            self.pump(out, true)?;
        }
        Ok(())
    }
}

#[test]
fn slow_consumer_is_dropped_and_counted() {
    let metrics = AppMetrics::default();
    let (tx, _rx) = mpsc::channel(1);
    let shared = StreamShared {
        header: vec![0xAA],
        consumers: Mutex::new(vec![Consumer { tx, sent_header: true }]),
        wake: Condvar::new(),
        cancelled: AtomicBool::new(false),
        ended: AtomicBool::new(false),
        started: AtomicBool::new(true),
        expires_at: u64::MAX,
    };
    shared.broadcast(&metrics, &[1]);
    assert_eq!(metrics.stream_backpressure.load(Ordering::Relaxed), 0);
    shared.broadcast(&metrics, &[2]);
    assert_eq!(metrics.stream_backpressure.load(Ordering::Relaxed), 1);
    assert!(locked(&shared.consumers).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn streams_local_opus_to_webm_for_multiple_consumers() {
    use kairo_sources::config::{AudioSourcesConfig, LyricsConfig, SourcesConfig};

    let audio_cfg: AudioSourcesConfig =
        serde_json::from_value(serde_json::json!({"local": true})).expect("audio sources config");
    let sources = Arc::new(
        SourceRegistry::new(
            &audio_cfg,
            &SourcesConfig::default(),
            &LyricsConfig::default(),
            Duration::from_secs(5),
        )
        .expect("source registry"),
    );
    let path = "crates/songbird/resources/Cloudkicker - Making Will Mad.webm";
    let track = match sources.load(path).await {
        LoadOutcome::Track(track) => track,
        other => panic!("local load failed: {other:?}"),
    };
    let codecs = Arc::new(TrackCodecs::new());
    let metrics = Arc::new(AppMetrics::default());
    let service = Arc::new(MediaStreamService::new(
        Arc::clone(&sources),
        Arc::clone(&codecs),
        Arc::clone(&metrics),
        Some(tokio::runtime::Handle::current()),
    ));
    let descriptor =
        service.create_from_track(track, Some("http://localhost:2333")).expect("create");
    assert_eq!(descriptor.format, "webm/opus");
    assert!(descriptor.url.starts_with("http://localhost:2333/v4/streams/"));
    let token = descriptor.url.split("token=").nth(1).expect("token in url").to_owned();
    assert_eq!(service.subscribe(&descriptor.id, "invalid").expect_err("bad token").status, 401);
    let (rx1, _) = service.subscribe(&descriptor.id, &token).expect("subscriber 1");
    let (rx2, _) = service.subscribe(&descriptor.id, &token).expect("subscriber 2");

    async fn take_chunks(mut rx: mpsc::Receiver<Vec<u8>>, count: usize) -> Vec<Vec<u8>> {
        let mut chunks = Vec::with_capacity(count);
        while chunks.len() < count {
            match tokio::time::timeout(Duration::from_secs(10), rx.recv()).await {
                Ok(Some(chunk)) => chunks.push(chunk),
                _ => break,
            }
        }
        chunks
    }
    let (a, b) = tokio::join!(take_chunks(rx1, 30), take_chunks(rx2, 30));
    assert_eq!(a.len(), 30, "first consumer chunks");
    assert_eq!(b.len(), 30, "second consumer chunks");
    assert_eq!(&a[0][..4], &[0x1A, 0x45, 0xDF, 0xA3]);
    assert_eq!(&b[0][..4], &[0x1A, 0x45, 0xDF, 0xA3]);
    assert_eq!(&a[1][..4], &[0x1F, 0x43, 0xB6, 0x75]);
    // The stream is live, so a consumer that joins later may miss the first clusters.
    assert!(a.contains(&b[29]) || b.contains(&a[29]), "consumers share the same clusters");
    assert!(metrics.stream_frames.load(Ordering::Relaxed) >= 7);
    assert_eq!(metrics.streams_created.load(Ordering::Relaxed), 1);
    assert!(service.delete(&descriptor.id));
    assert!(service.subscribe(&descriptor.id, &token).is_err());
    service.shutdown();
}

#[test]
fn waiting_ends_at_expiry_and_reports_a_resume() {
    let shared = Arc::new(StreamShared {
        header: Vec::new(),
        consumers: Mutex::new(Vec::new()),
        wake: Condvar::new(),
        cancelled: AtomicBool::new(false),
        ended: AtomicBool::new(false),
        started: AtomicBool::new(true),
        expires_at: now_millis() + 300,
    });
    let begin = Instant::now();
    assert_eq!(wait_for_consumer(&shared), Wait::Stop);
    assert!(begin.elapsed() < Duration::from_secs(2));

    let shared = Arc::new(StreamShared {
        header: Vec::new(),
        consumers: Mutex::new(Vec::new()),
        wake: Condvar::new(),
        cancelled: AtomicBool::new(false),
        ended: AtomicBool::new(false),
        started: AtomicBool::new(true),
        expires_at: u64::MAX,
    });
    let waiter = std::thread::spawn({
        let shared = Arc::clone(&shared);
        move || wait_for_consumer(&shared)
    });
    std::thread::sleep(Duration::from_millis(50));
    let (tx, _rx) = mpsc::channel(1);
    locked(&shared.consumers).push(Consumer { tx, sent_header: false });
    shared.wake.notify_all();
    assert_eq!(waiter.join().unwrap(), Wait::Resumed);
    assert_eq!(wait_for_consumer(&shared), Wait::Ready);
}

#[test]
fn pacer_bursts_then_keeps_real_time() {
    let mut pacer = Pacer::new();
    assert!((0..PREBUFFER_FRAMES).all(|_| pacer.advance().is_none()));
    assert_eq!(pacer.advance(), Some(pacer.start + Duration::from_millis(20)));
}

#[tokio::test]
async fn active_streams_are_capped() {
    use kairo_sources::config::{AudioSourcesConfig, LyricsConfig, SourcesConfig};

    let audio_cfg: AudioSourcesConfig =
        serde_json::from_value(serde_json::json!({"local": true})).expect("audio sources config");
    let sources = Arc::new(
        SourceRegistry::new(
            &audio_cfg,
            &SourcesConfig::default(),
            &LyricsConfig::default(),
            Duration::from_secs(5),
        )
        .expect("source registry"),
    );
    let LoadOutcome::Track(track) =
        sources.load("crates/songbird/resources/Cloudkicker - Making Will Mad.webm").await
    else {
        panic!("local load failed");
    };
    let service = Arc::new(MediaStreamService::new(
        sources,
        Arc::new(TrackCodecs::new()),
        Arc::new(AppMetrics::default()),
        None,
    ));
    for _ in 0..MAX_STREAMS {
        service.create_from_track(track.make_clone(), None).expect("below the cap");
    }
    assert_eq!(service.create_from_track(track, None).expect_err("over the cap").status, 429);
    assert_eq!(service.active_count(), MAX_STREAMS);
}
