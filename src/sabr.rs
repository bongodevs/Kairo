//! Recover an early SABR interruption without resetting the decoder or its frame clock.
use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use player::track::TrackStream;
use player::{AudioTrack, AudioTrackInfo, Result};
use sha2::{Digest, Sha256};
use symphonia_core::io::MediaSource;

// Cover the first minute of YouTube audio while bounding the cost of replaying a prefix.
const MAX_REPLAY: u64 = 2 * 1024 * 1024;
// Leave headroom before the default 10s stuck threshold. The source has blocking HTTP
// calls of its own, so timed-out work continues to count against the limit until it exits.
const RECOVERY_TIMEOUT: Duration = Duration::from_secs(8);
static RECOVERIES: Gate = Gate::new(4);
static STARTS: Gate = Gate::new(4);
const MAX_WAITERS: usize = 256;

// These calls run on the player's blocking decode threads. Queue in arrival order
// and wake only the next waiter. Active players never hold an opening permit.
struct Gate(Mutex<Slots>);
struct Slots {
    free: usize,
    queue: VecDeque<Arc<Condvar>>,
}
struct Permit<'a> {
    gate: &'a Gate,
}

impl Gate {
    const fn new(free: usize) -> Self {
        Self(Mutex::new(Slots {
            free,
            queue: VecDeque::new(),
        }))
    }

    fn acquire(&self, deadline: Instant) -> Option<Permit<'_>> {
        let mut slots = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if slots.free > 0 && slots.queue.is_empty() {
            slots.free -= 1;
            return Some(Permit { gate: self });
        }
        if slots.queue.len() >= MAX_WAITERS {
            return None;
        }
        let ready = Arc::new(Condvar::new());
        slots.queue.push_back(ready.clone());
        loop {
            if Instant::now() >= deadline {
                slots.queue.retain(|c| !Arc::ptr_eq(c, &ready));
                slots.wake_next();
                return None;
            }
            if slots.free > 0 && slots.queue.front().is_some_and(|c| Arc::ptr_eq(c, &ready)) {
                slots.queue.pop_front();
                slots.free -= 1;
                slots.wake_next();
                return Some(Permit { gate: self });
            }
            let left = deadline.saturating_duration_since(Instant::now());
            slots = ready
                .wait_timeout(slots, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }
}

impl Slots {
    fn wake_next(&self) {
        if self.free > 0 {
            if let Some(next) = self.queue.front() {
                next.notify_one();
            }
        }
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut slots = self.gate.0.lock().unwrap_or_else(|e| e.into_inner());
        slots.free += 1;
        slots.wake_next();
    }
}

/// Apply to playback tracks only. The source determines whether each opened stream uses SABR.
pub fn recoverable(track: Box<dyn AudioTrack>) -> Box<dyn AudioTrack> {
    if track.info().is_stream || !matches!(track.source_name(), "youtube" | "ripsrc") {
        return track;
    }
    Box::new(Recoverable(Arc::from(track)))
}

struct Recoverable(Arc<dyn AudioTrack>);

#[derive(Clone, Copy)]
enum Open {
    Start,
    Seek(u64),
    Fallback(usize),
}

impl Open {
    fn stream(self, track: &dyn AudioTrack) -> Result<Option<TrackStream>> {
        match self {
            Self::Start => track.open_stream().map(Some),
            Self::Seek(ms) => track.open_stream_at(ms).map(Some),
            Self::Fallback(attempt) => track.open_fallback_stream(attempt),
        }
    }
}

impl Recoverable {
    fn wrap(&self, mut stream: TrackStream, open: Open) -> TrackStream {
        if stream.seek_by_restart && !stream.source.is_seekable() {
            let track = Arc::clone(&self.0);
            stream.source = Box::new(Replay {
                source: stream.source,
                position: 0,
                digest: Sha256::new(),
                reopen: Some(Box::new(move || {
                    // An ordinary seek on the original track reuses its failed SABR session.
                    let fresh = track.clone_track();
                    let stream = open.stream(fresh.as_ref()).ok()??;
                    stream.seek_by_restart.then_some(stream.source)
                })),
            });
        }
        stream
    }
}

impl AudioTrack for Recoverable {
    fn info(&self) -> &AudioTrackInfo {
        self.0.info()
    }
    fn source_name(&self) -> &str {
        self.0.source_name()
    }
    fn open_stream(&self) -> Result<TrackStream> {
        let _slot = if self.source_name() == "youtube" {
            Some(start_permit()?)
        } else {
            None
        };
        Ok(self.wrap(self.0.open_stream()?, Open::Start))
    }
    fn open_stream_at(&self, ms: u64) -> Result<TrackStream> {
        Ok(self.wrap(self.0.open_stream_at(ms)?, Open::Seek(ms)))
    }
    fn open_fallback_stream(&self, attempt: usize) -> Result<Option<TrackStream>> {
        let _slot = start_permit()?;
        Ok(self
            .0
            .open_fallback_stream(attempt)?
            .map(|s| self.wrap(s, Open::Fallback(attempt))))
    }
    fn clone_track(&self) -> Box<dyn AudioTrack> {
        recoverable(self.0.clone_track())
    }
    fn encode(&self, out: &mut Vec<u8>) -> Result<()> {
        self.0.encode(out)
    }
    fn plugin_info(&self) -> serde_json::Map<String, serde_json::Value> {
        self.0.plugin_info()
    }
}

fn start_permit() -> Result<Permit<'static>> {
    STARTS
        .acquire(Instant::now() + Duration::from_secs(6))
        .ok_or_else(|| {
            player::FriendlyException::common("YouTube playback queue is busy. Please retry.")
        })
}

type Reopen = Box<dyn FnOnce() -> Option<Box<dyn MediaSource>> + Send + Sync>;

struct Replay {
    source: Box<dyn MediaSource>,
    position: u64,
    digest: Sha256,
    reopen: Option<Reopen>,
}

impl Replay {
    fn resume(&mut self, buf: &mut [u8]) -> Option<usize> {
        let reopen = self.reopen.take()?;
        let deadline = Instant::now() + RECOVERY_TIMEOUT;
        let permit = RECOVERIES.acquire(deadline).or_else(|| {
            tracing::warn!("SABR recovery queue full or expired");
            None
        })?;
        let position = self.position;
        let expected = self.digest.clone();
        let (tx, rx) = mpsc::sync_channel(1);
        tracing::info!(bytes = position, "Reopening interrupted SABR stream");
        std::thread::Builder::new()
            .name("sabr-recovery".into())
            .spawn(move || {
                let _permit = permit;
                if Instant::now() >= deadline {
                    return;
                }
                let _ = tx.send(Self::verify(reopen, position, expected, deadline));
            })
            .ok()?;
        let (fresh, byte) = rx
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|_| tracing::warn!("SABR recovery timed out or stopped"))
            .ok()??;
        self.source = fresh;
        buf[0] = byte;
        tracing::info!(bytes = position, "Resumed interrupted SABR stream");
        Some(1)
    }

    fn verify(
        reopen: Reopen,
        position: u64,
        expected: Sha256,
        deadline: Instant,
    ) -> Option<(Box<dyn MediaSource>, u8)> {
        let mut fresh = reopen().or_else(|| {
            tracing::warn!("Could not open a replacement SABR stream");
            None
        })?;
        let mut digest = Sha256::new();
        let mut prefix = fresh.by_ref().take(position);
        let mut scratch = [0; 8192];
        while prefix.limit() > 0 {
            if Instant::now() >= deadline {
                return None;
            }
            let n = prefix
                .read(&mut scratch)
                .map_err(|_| {
                    tracing::warn!(
                        remaining = prefix.limit(),
                        "Replacement SABR stream stopped during verification"
                    );
                })
                .ok()?;
            if n == 0 {
                return None;
            }
            digest.update(&scratch[..n]);
        }
        // Compare every byte, including headers, before continuing the existing demuxer.
        if digest.finalize() != expected.finalize() {
            tracing::warn!("Replacement SABR bytes differ; refusing to splice streams");
            return None;
        }
        // Require progress, otherwise an empty replacement would mask the original error.
        let mut next = [0];
        fresh.read_exact(&mut next).ok()?;
        Some((fresh, next[0]))
    }
}

impl Read for Replay {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let n = match self.source.read(buf) {
            Ok(n) => n,
            // The source crate currently exposes the protection status only in the I/O error.
            Err(err) if self.position > 0 && self.reopen.is_some() => {
                let message = err.to_string();
                if !message.starts_with("SABR session truncated after ")
                    || !message.ends_with("(stream protection status 2: attestation still pending)")
                {
                    return Err(err);
                }
                self.resume(buf).ok_or(err)?
            }
            Err(err) => return Err(err),
        };
        self.position += n as u64;
        if self.position > MAX_REPLAY {
            self.reopen = None;
        } else if self.reopen.is_some() {
            self.digest.update(&buf[..n]);
        }
        Ok(n)
    }
}

impl Seek for Replay {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.source.seek(pos)
    }
}

impl MediaSource for Replay {
    fn is_seekable(&self) -> bool {
        false
    }
    fn byte_len(&self) -> Option<u64> {
        self.source.byte_len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use symphonia_core::io::ReadOnlySource;

    const PENDING: &str = "SABR session truncated after 60001ms of 329081ms (stream protection status 2: attestation still pending)";

    #[test]
    fn timed_out_waiters_do_not_bypass_or_block_the_queue() {
        let gate = Gate::new(1);
        let slot = gate.acquire(Instant::now()).unwrap();
        assert!(gate.acquire(Instant::now()).is_none());
        drop(slot);
        assert!(gate.acquire(Instant::now()).is_some());
    }

    #[test]
    fn burst_of_128_players_shares_four_slots_without_dropping_or_leaking() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Barrier,
        };
        const PLAYERS: usize = 128;
        let gate = Gate::new(4);
        let barrier = Barrier::new(PLAYERS);
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..PLAYERS {
                scope.spawn(|| {
                    barrier.wait();
                    let _permit = gate.acquire(Instant::now() + RECOVERY_TIMEOUT).unwrap();
                    peak.fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(5));
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        assert_eq!(peak.load(Ordering::SeqCst), 4);
        let slots = gate.0.lock().unwrap();
        assert_eq!(slots.free, 4);
        assert!(slots.queue.is_empty());
    }

    #[test]
    fn simultaneous_cutoffs_preserve_each_players_bytes() {
        let barrier = std::sync::Barrier::new(64);
        std::thread::scope(|scope| {
            for id in 0..64u8 {
                let barrier = &barrier;
                scope.spawn(move || {
                    let mut reader = stream(
                        vec![id; 8193],
                        PENDING,
                        Box::new(move || {
                            std::thread::sleep(Duration::from_millis(5));
                            Some(Box::new(Cursor::new(vec![id; 16384])))
                        }),
                    );
                    barrier.wait();
                    let mut actual = vec![];
                    reader.read_to_end(&mut actual).unwrap();
                    assert_eq!(actual.len(), 16384);
                    assert!(actual.iter().all(|b| *b == id));
                });
            }
        });
    }

    struct Cutoff(Cursor<Vec<u8>>, &'static str);

    impl Read for Cutoff {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.read(buf)?;
            if n == 0 {
                return Err(io::Error::other(self.1));
            }
            Ok(n)
        }
    }

    fn stream(bytes: Vec<u8>, error: &'static str, reopen: Reopen) -> Replay {
        Replay {
            source: Box::new(ReadOnlySource::new(Cutoff(Cursor::new(bytes), error))),
            position: 0,
            digest: Sha256::new(),
            reopen: Some(reopen),
        }
    }

    #[test]
    fn interrupted_stream_resumes_at_exact_byte_across_read_boundaries() {
        let original: Vec<u8> = (0..=255).cycle().take(1_150_000).collect();
        let replacement = original.clone();
        let mut reader = stream(
            original[..1_030_017].to_vec(),
            PENDING,
            Box::new(move || Some(Box::new(Cursor::new(replacement)))),
        );
        let mut actual = vec![];
        reader.read_to_end(&mut actual).unwrap();
        assert_eq!(actual, original);
    }

    #[test]
    fn invalid_replacements_preserve_the_original_failure() {
        for bytes in [b"ab".to_vec(), b"abc".to_vec(), b"xbcdef".to_vec()] {
            let mut reader = stream(
                b"abc".to_vec(),
                PENDING,
                Box::new(move || Some(Box::new(Cursor::new(bytes)))),
            );
            let mut data = vec![];
            assert_eq!(
                reader.read_to_end(&mut data).unwrap_err().to_string(),
                PENDING
            );
            assert_eq!(data, b"abc");
        }
    }

    #[test]
    fn second_truncation_is_terminal() {
        let mut reader = stream(
            b"abc".to_vec(),
            PENDING,
            Box::new(|| {
                Some(Box::new(ReadOnlySource::new(Cutoff(
                    Cursor::new(b"abcdef".to_vec()),
                    PENDING,
                ))))
            }),
        );
        let mut data = vec![];
        assert!(reader.read_to_end(&mut data).is_err());
        assert_eq!(data, b"abcdef");
        assert!(reader.reopen.is_none());
    }

    #[test]
    fn never_retry_rejection_unrelated_errors_or_late_failures() {
        for (size, error) in [
            (0, PENDING),
            (MAX_REPLAY as usize + 1, PENDING),
            (12, "SABR session truncated after 60001ms (stream protection status 3: attestation rejected)"),
            (12, "connection lost"),
        ] {
            let mut reader = stream(vec![0; size], error, Box::new(|| None));
            assert_eq!(reader.read_to_end(&mut vec![]).unwrap_err().to_string(), error);
            assert_eq!(reader.reopen.is_some(), size <= MAX_REPLAY as usize);
        }
    }
}
