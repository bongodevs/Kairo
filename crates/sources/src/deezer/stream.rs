use std::future::Future;
use std::io::{self, SeekFrom};
use std::pin::Pin;
use std::sync::Mutex;
use std::task::{Context, Poll, ready};

use async_trait::async_trait;
use blowfish::Blowfish;
use cbc::Decryptor;
use cbc::cipher::{BlockDecryptMut, KeyIvInit};
use futures_util::{Stream, StreamExt};
use reqwest::header::{CONTENT_LENGTH, RANGE};
use songbird::input::core::io::MediaSource;
use songbird::input::{
    AsyncAdapterStream, AsyncMediaSource, AudioStream, AudioStreamError, Compose, Input,
};
use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};

const CHUNK_SIZE: usize = 2048;
const STREAM_BUFFER_BYTES: usize = 256 * 1024;
const DEEZER_IV: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

type ByteStream = Pin<Box<dyn Stream<Item = Result<Vec<u8>, reqwest::Error>> + Send>>;
type SeekFut = Pin<Box<dyn Future<Output = Result<(ByteStream, Option<u64>), String>> + Send>>;

pub(crate) struct DeezerInput {
    pub client: crate::outbound::MediaClient,
    pub url: String,
    pub key: [u8; 16],
    pub content_length: Option<u64>,
}

impl From<DeezerInput> for Input {
    fn from(val: DeezerInput) -> Self {
        Self::Lazy(Box::new(val))
    }
}

#[async_trait]
impl Compose for DeezerInput {
    fn create(&mut self) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        Err(AudioStreamError::Unsupported)
    }

    async fn create_async(
        &mut self,
    ) -> Result<AudioStream<Box<dyn MediaSource>>, AudioStreamError> {
        let (stream, probed_len) = open_stream(&self.client, &self.url, None)
            .await
            .map_err(|e| AudioStreamError::Fail(e.into()))?;
        let media = DeezerStream {
            client: self.client.clone(),
            url: self.url.clone(),
            key: self.key,
            len: self.content_length.or(probed_len),
            pos: 0,
            chunk_idx: 0,
            skip_in_chunk: 0,
            stream: Mutex::new(stream),
            stream_eof: false,
            raw_buf: Vec::with_capacity(CHUNK_SIZE * 2),
            plain_buf: Vec::new(),
            plain_off: 0,
            pending_seek: Mutex::new(None),
        };
        Ok(AudioStream {
            input: Box::new(AsyncAdapterStream::new(Box::new(media), STREAM_BUFFER_BYTES))
                as Box<dyn MediaSource>,
        })
    }

    fn should_create_async(&self) -> bool {
        true
    }
}

async fn open_stream(
    client: &crate::outbound::MediaClient,
    url: &str,
    offset: Option<u64>,
) -> Result<(ByteStream, Option<u64>), String> {
    let mut req = client.get(url);
    if let Some(byte_offset) = offset {
        req = req.header(RANGE, format!("bytes={byte_offset}-"));
    }
    let res = req.send().await.map_err(|e| format!("Deezer stream failed: {e}"))?;
    if !res.status().is_success() {
        return Err(format!("Deezer CDN returned HTTP {}", res.status()));
    }
    let len = res
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok());
    Ok((Box::pin(res.bytes_stream().map(|item| item.map(|b| b.to_vec()))), len))
}

fn decrypt_chunk(key: &[u8; 16], chunk: &mut [u8]) -> io::Result<()> {
    let mut dec = Decryptor::<Blowfish>::new_from_slices(key, &DEEZER_IV)
        .map_err(|e| io::Error::other(format!("Blowfish init error: {e}")))?;
    let (blocks, _) = chunk.as_chunks_mut::<8>();
    for block in blocks {
        dec.decrypt_block_mut(block.into());
    }
    Ok(())
}

struct PendingSeek {
    target_pos: u64,
    target_chunk: u64,
    skip: usize,
    fut: SeekFut,
}

struct DeezerStream {
    client: crate::outbound::MediaClient,
    url: String,
    key: [u8; 16],
    len: Option<u64>,
    pos: u64,
    chunk_idx: u64,
    skip_in_chunk: usize,
    stream: Mutex<ByteStream>,
    stream_eof: bool,
    raw_buf: Vec<u8>,
    plain_buf: Vec<u8>,
    plain_off: usize,
    pending_seek: Mutex<Option<PendingSeek>>,
}

impl AsyncRead for DeezerStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            if self.plain_off < self.plain_buf.len() {
                let avail = &self.plain_buf[self.plain_off..];
                let to_copy = avail.len().min(buf.remaining());
                buf.put_slice(&avail[..to_copy]);
                self.plain_off += to_copy;
                self.pos += to_copy as u64;
                if self.plain_off >= self.plain_buf.len() {
                    self.plain_buf.clear();
                    self.plain_off = 0;
                }
                return Poll::Ready(Ok(()));
            }

            if self.raw_buf.len() >= CHUNK_SIZE || (self.stream_eof && !self.raw_buf.is_empty()) {
                let take = self.raw_buf.len().min(CHUNK_SIZE);
                let mut block: Vec<u8> = self.raw_buf.drain(..take).collect();
                if take == CHUNK_SIZE && self.chunk_idx.is_multiple_of(3) {
                    decrypt_chunk(&self.key, &mut block)?;
                }
                self.chunk_idx += 1;
                let skip = self.skip_in_chunk.min(block.len());
                self.skip_in_chunk = 0;
                self.plain_buf = block;
                self.plain_off = skip;
                continue;
            }

            if self.stream_eof {
                return Poll::Ready(Ok(()));
            }

            let next = {
                let mut guard = self.stream.lock().unwrap_or_else(|e| e.into_inner());
                ready!(guard.as_mut().poll_next(cx))
            };
            match next {
                Some(Ok(chunk)) => {
                    if !chunk.is_empty() {
                        self.raw_buf.extend_from_slice(&chunk);
                    }
                }
                Some(Err(err)) => return Poll::Ready(Err(io::Error::other(err))),
                None => self.stream_eof = true,
            }
        }
    }
}

impl AsyncSeek for DeezerStream {
    fn start_seek(self: Pin<&mut Self>, position: SeekFrom) -> io::Result<()> {
        let target: i128 = match position {
            SeekFrom::Start(n) => i128::from(n),
            SeekFrom::Current(d) => i128::from(self.pos) + i128::from(d),
            SeekFrom::End(d) => {
                let total = self.len.ok_or(io::ErrorKind::Unsupported)?;
                i128::from(total) + i128::from(d)
            }
        };
        if target < 0 {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "seek before start"));
        }
        let target_pos = u64::try_from(target)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "seek overflow"))?;
        let target_chunk = target_pos / (CHUNK_SIZE as u64);
        let skip = usize::try_from(target_pos % (CHUNK_SIZE as u64)).unwrap_or(0);
        let byte_start = target_chunk * (CHUNK_SIZE as u64);

        let client = self.client.clone();
        let url = self.url.clone();
        let fut = Box::pin(async move { open_stream(&client, &url, Some(byte_start)).await });
        *self.pending_seek.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(PendingSeek { target_pos, target_chunk, skip, fut });
        Ok(())
    }

    fn poll_complete(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<u64>> {
        let pending = self.pending_seek.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(mut pending) = pending else {
            return Poll::Ready(Ok(self.pos));
        };
        match pending.fut.as_mut().poll(cx) {
            Poll::Pending => {
                *self.pending_seek.lock().unwrap_or_else(|e| e.into_inner()) = Some(pending);
                Poll::Pending
            }
            Poll::Ready(Ok((stream, _))) => {
                *self.stream.lock().unwrap_or_else(|e| e.into_inner()) = stream;
                self.stream_eof = false;
                self.raw_buf.clear();
                self.plain_buf.clear();
                self.plain_off = 0;
                self.pos = pending.target_pos;
                self.chunk_idx = pending.target_chunk;
                self.skip_in_chunk = pending.skip;
                Poll::Ready(Ok(self.pos))
            }
            Poll::Ready(Err(err)) => Poll::Ready(Err(io::Error::other(err))),
        }
    }
}

#[async_trait]
impl AsyncMediaSource for DeezerStream {
    fn is_seekable(&self) -> bool {
        self.len.is_some()
    }

    async fn byte_len(&self) -> Option<u64> {
        self.len
    }

    async fn try_resume(
        &mut self,
        offset: u64,
    ) -> Result<Box<dyn AsyncMediaSource>, AudioStreamError> {
        let target_chunk = offset / (CHUNK_SIZE as u64);
        let skip = usize::try_from(offset % (CHUNK_SIZE as u64)).unwrap_or(0);
        let (stream, _) =
            open_stream(&self.client, &self.url, Some(target_chunk * (CHUNK_SIZE as u64)))
                .await
                .map_err(|e| AudioStreamError::Fail(e.into()))?;
        Ok(Box::new(DeezerStream {
            client: self.client.clone(),
            url: self.url.clone(),
            key: self.key,
            len: self.len,
            pos: offset,
            chunk_idx: target_chunk,
            skip_in_chunk: skip,
            stream: Mutex::new(stream),
            stream_eof: false,
            raw_buf: Vec::with_capacity(CHUNK_SIZE * 2),
            plain_buf: Vec::new(),
            plain_off: 0,
            pending_seek: Mutex::new(None),
        }))
    }
}
