use std::collections::HashMap;

use aes::Aes128;
use aes::cipher::generic_array::GenericArray;
use aes::cipher::{BlockDecrypt, KeyInit};
use reqwest::header::RANGE;
use reqwest::{StatusCode, Url};

#[derive(Clone)]
pub(super) struct Segment {
    pub url: String,
    pub seq: Option<u64>,
    pub is_init: bool,
    pub discontinuity: bool,
    pub byte_range: Option<(u64, u64)>,
    pub key: Option<SegmentKey>,
}

#[derive(Clone)]
pub(super) struct SegmentKey {
    pub uri: String,
    pub iv: [u8; 16],
}

pub(super) struct MediaPlaylist {
    pub segments: Vec<Segment>,
    pub ended: bool,
    pub target_duration_secs: u64,
    pub discontinuity_seq: u64,
}

pub(super) enum FetchError {
    Status(StatusCode),
    Other(String),
}

impl FetchError {
    pub fn into_string(self) -> String {
        match self {
            Self::Status(status) => format!("HLS returned HTTP {status}"),
            Self::Other(msg) => msg,
        }
    }

    pub fn is_gone(&self) -> bool {
        matches!(self, Self::Status(StatusCode::NOT_FOUND | StatusCode::GONE))
    }
}

pub(super) async fn resolve_media_playlist(
    client: &crate::outbound::MediaClient,
    playlist_url: &str,
    headers: &super::headers::Headers,
    live_mode: bool,
) -> Result<(Url, MediaPlaylist), String> {
    let (base, body) = fetch_text(client, playlist_url, headers).await?;

    if body.contains("#EXT-X-STREAM-INF") || body.contains("#EXT-X-MEDIA:") {
        let variant_rel =
            best_audio_uri(&body)
                .or_else(|| {
                    if live_mode { best_live_variant_uri(&body) } else { best_variant_uri(&body) }
                })
                .ok_or_else(|| String::from("HLS master playlist missing variant URL"))?;
        let variant_url = child_url(&base, variant_rel)?;
        let (variant_url, media_body) = fetch_text(client, variant_url.as_str(), headers).await?;
        let playlist = parse_media_playlist(&variant_url, &media_body)?;
        return Ok((variant_url, playlist));
    }

    let playlist = parse_media_playlist(&base, &body)?;
    Ok((base, playlist))
}

fn best_audio_uri(master: &str) -> Option<&str> {
    let mut fallback = None;
    let mut default_audio = None;
    for raw in master.lines() {
        let line = raw.trim();
        let Some(attrs) = line.strip_prefix("#EXT-X-MEDIA:") else {
            continue;
        };
        if !attrs.contains("TYPE=AUDIO") {
            continue;
        }
        let Some(uri) = extract_quoted_attr(attrs, "URI") else {
            continue;
        };
        if attrs.contains("DEFAULT=YES") {
            default_audio = Some(uri);
        } else {
            fallback.get_or_insert(uri);
        }
    }
    default_audio.or(fallback)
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

/// Picks audio-only stream first, otherwise the lowest-bandwidth AAC-LC or muxed variant.
fn best_live_variant_uri(master: &str) -> Option<&str> {
    let mut audio_only: Option<(u64, &str)> = None;
    let mut aac_lc_muxed: Option<(u64, &str)> = None;
    let mut lowest: Option<(u64, &str)> = None;
    let mut pending: Option<(u64, bool, bool)> = None;

    for raw in master.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(attrs) = line.strip_prefix("#EXT-X-STREAM-INF:") {
            let bw = parse_bandwidth(attrs).unwrap_or(0);
            let codecs = extract_quoted_attr(attrs, "CODECS").unwrap_or("");
            let has_video = ["avc1", "hvc1", "hev1", "vp09", "vp9", "av01", "mp4v"]
                .iter()
                .any(|v| codecs.contains(v));
            let is_audio_only = (!codecs.is_empty() && !has_video)
                || attrs.contains("audio_only")
                || (!attrs.contains("RESOLUTION=") && codecs.contains("mp4a"));
            let has_aac_lc = codecs.contains("mp4a.40.2");
            pending = Some((bw, is_audio_only, has_aac_lc));
            continue;
        }
        if line.starts_with('#') {
            continue;
        }
        let (bw, is_audio_only, has_aac_lc) =
            pending.take().unwrap_or((0, line.contains("audio_only"), false));
        if is_audio_only && audio_only.is_none_or(|(best_bw, _)| bw > best_bw) {
            audio_only = Some((bw, line));
        }
        if has_aac_lc && aac_lc_muxed.is_none_or(|(best_bw, _)| bw < best_bw) {
            aac_lc_muxed = Some((bw, line));
        }
        if lowest.is_none_or(|(best_bw, _)| bw < best_bw) {
            lowest = Some((bw, line));
        }
    }

    audio_only.or(aac_lc_muxed).or(lowest).map(|(_, uri)| uri)
}

fn parse_bandwidth(attrs: &str) -> Option<u64> {
    let after = attrs.split("BANDWIDTH=").nth(1)?;
    let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

pub(super) fn parse_media_playlist(base: &Url, body: &str) -> Result<MediaPlaylist, String> {
    let mut segments = Vec::new();
    let mut media_seq = None;
    let mut discontinuity_seq: u64 = 0;
    let mut target_duration_secs: u64 = 5;
    let mut seg_index: u64 = 0;
    let mut ended = false;
    let mut pending_discontinuity = false;
    let mut active_key: Option<(String, Option<[u8; 16]>)> = None;
    let mut pending_range: Option<(u64, u64)> = None;
    let mut next_range_offset: u64 = 0;

    for raw in body.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if let Some(val) = line.strip_prefix("#EXT-X-TARGETDURATION:") {
            if let Ok(secs) = val.trim().parse::<u64>() {
                target_duration_secs = secs.max(1);
            }
            continue;
        }
        if let Some(val) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            if let Ok(seq) = val.trim().parse::<u64>() {
                media_seq = Some(seq);
            }
            continue;
        }
        if let Some(val) = line.strip_prefix("#EXT-X-DISCONTINUITY-SEQUENCE:") {
            if let Ok(seq) = val.trim().parse::<u64>() {
                discontinuity_seq = seq;
            }
            continue;
        }
        if line == "#EXT-X-DISCONTINUITY" {
            pending_discontinuity = true;
            continue;
        }
        if line == "#EXT-X-ENDLIST" {
            ended = true;
            continue;
        }
        if let Some(attrs) = line.strip_prefix("#EXT-X-MAP:") {
            if let Some(uri) = extract_quoted_attr(attrs, "URI") {
                let url = child_url(base, uri)?;
                let byte_range =
                    extract_quoted_attr(attrs, "BYTERANGE").and_then(|r| parse_byte_range(r, 0));
                segments.push(Segment {
                    url: url.into(),
                    seq: None,
                    is_init: true,
                    discontinuity: false,
                    byte_range,
                    key: None,
                });
            }
            continue;
        }
        if let Some(spec) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            if let Some(range) = parse_byte_range(spec, next_range_offset) {
                next_range_offset = range.1.saturating_add(1);
                pending_range = Some(range);
            }
            continue;
        }
        if let Some(attrs) = line.strip_prefix("#EXT-X-KEY:") {
            if attrs.contains("METHOD=NONE") {
                active_key = None;
            } else if attrs.contains("METHOD=AES-128")
                && let Some(uri) = extract_quoted_attr(attrs, "URI")
            {
                let resolved: String = child_url(base, uri)?.into();
                let explicit_iv = extract_hex_iv(attrs);
                active_key = Some((resolved, explicit_iv));
            }
            continue;
        }
        if line.starts_with('#') {
            continue;
        }

        let seq = media_seq.map(|base| base.saturating_add(seg_index));
        let url = child_url(base, line)?;
        let key = active_key.as_ref().map(|(uri, explicit_iv)| SegmentKey {
            uri: uri.clone(),
            iv: explicit_iv.unwrap_or_else(|| {
                let mut bytes = [0u8; 16];
                bytes[8..].copy_from_slice(&seq.unwrap_or(seg_index).to_be_bytes());
                bytes
            }),
        });
        segments.push(Segment {
            url: url.into(),
            seq,
            is_init: false,
            discontinuity: std::mem::take(&mut pending_discontinuity),
            byte_range: pending_range.take(),
            key,
        });
        seg_index += 1;
    }

    Ok(MediaPlaylist { segments, ended, target_duration_secs, discontinuity_seq })
}

fn parse_byte_range(raw: &str, default_offset: u64) -> Option<(u64, u64)> {
    let trimmed = raw.trim().trim_matches('"');
    let (len_str, off_str) = match trimmed.split_once('@') {
        Some((len, off)) => (len, Some(off)),
        None => (trimmed, None),
    };
    let len = len_str.parse::<u64>().ok().filter(|&n| n > 0)?;
    let offset = match off_str {
        Some(o) => o.parse::<u64>().ok()?,
        None => default_offset,
    };
    let end = offset.checked_add(len)?.checked_sub(1)?;
    Some((offset, end))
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

pub(crate) fn aes128_cbc_decrypt_in_place(key: &[u8; 16], iv: &[u8; 16], buf: &mut [u8]) {
    let cipher = Aes128::new(GenericArray::from_slice(key));
    let mut prev = *iv;
    for block in buf.as_chunks_mut::<16>().0 {
        let next_prev = *block;
        cipher.decrypt_block(GenericArray::from_mut_slice(block));
        for (plain, iv_byte) in block.iter_mut().zip(prev.iter()) {
            *plain ^= *iv_byte;
        }
        prev = next_prev;
    }
}

pub(super) fn decrypt_segment(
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

pub(super) fn is_mpeg_ts(bytes: &[u8]) -> bool {
    bytes.len() >= 188 && bytes[0] == 0x47 && (bytes.len() == 188 || bytes[188] == 0x47)
}

/// Strips a leading ID3v2 tag (often prepended to live ADTS segments) so ADTS sync cannot misfire.
pub(super) fn strip_id3v2(bytes: &[u8]) -> &[u8] {
    if bytes.len() >= 10 && bytes[..3] == *b"ID3" && bytes[6..10].iter().all(|&b| b < 0x80) {
        let tag_len = (usize::from(bytes[6]) << 21)
            | (usize::from(bytes[7]) << 14)
            | (usize::from(bytes[8]) << 7)
            | usize::from(bytes[9]);
        let footer = if (bytes[5] & 0x10) != 0 { 10 } else { 0 };
        let total = 10usize.saturating_add(tag_len).saturating_add(footer);
        if total <= bytes.len() {
            return &bytes[total..];
        }
    }
    bytes
}

/// Extracts elementary audio frames (ADTS AAC / MP3) from 188-byte MPEG-TS packets.
pub(super) fn extract_ts_audio(bytes: &[u8], audio_pid: &mut Option<u16>) -> Vec<u8> {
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

fn child_url(base: &Url, child: &str) -> Result<Url, String> {
    let url = base.join(child).map_err(|e| format!("invalid HLS child URL: {e}"))?;
    if base.scheme() == "https" && url.scheme() != "https" {
        return Err(crate::outbound::blocked(
            "HLS HTTPS downgrade",
            "Use HTTPS for every child of an HTTPS playlist",
        )
        .to_string());
    }
    Ok(url)
}

pub(super) async fn fetch_text(
    client: &crate::outbound::MediaClient,
    url: &str,
    headers: &super::headers::Headers,
) -> Result<(Url, String), String> {
    let res = hls_get(client, url, headers, None).await.map_err(FetchError::into_string)?;
    let base = res.url().clone();
    let bytes = read_body(res, 1024 * 1024).await.map_err(FetchError::into_string)?;
    let text =
        String::from_utf8(bytes).map_err(|_| String::from("invalid HLS playlist encoding"))?;
    Ok((base, text))
}

pub(super) async fn fetch_bytes_status(
    client: &crate::outbound::MediaClient,
    url: &str,
    headers: &super::headers::Headers,
    byte_range: Option<(u64, u64)>,
) -> Result<Vec<u8>, FetchError> {
    let res = hls_get(client, url, headers, byte_range).await?;
    const SEGMENT_LIMIT: usize = 8 * 1024 * 1024;
    let Some((start, end)) = byte_range else { return read_body(res, SEGMENT_LIMIT).await };
    let invalid = || FetchError::Other("invalid HLS byte range response".into());
    let header = res
        .headers()
        .get(reqwest::header::CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .ok_or_else(invalid)?;
    let (span, total) = header.split_once('/').ok_or_else(invalid)?;
    if res.status() != StatusCode::PARTIAL_CONTENT
        || !span.eq_ignore_ascii_case(&format!("bytes {start}-{end}"))
        || !(total == "*" || total.parse::<u64>().is_ok_and(|len| len > end))
    {
        return Err(invalid());
    }
    let expected = end
        .checked_sub(start)
        .and_then(|n| n.checked_add(1))
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(invalid)?;
    let bytes = read_body(res, expected.min(SEGMENT_LIMIT)).await?;
    if bytes.len() != expected {
        return Err(invalid());
    }
    Ok(bytes)
}

pub(super) async fn fetch_key(
    client: &crate::outbound::MediaClient,
    url: &str,
    headers: &super::headers::Headers,
) -> Result<Vec<u8>, FetchError> {
    let res = hls_get(client, url, headers, None).await?;
    read_body(res, 16).await
}

async fn read_body(mut res: reqwest::Response, limit: usize) -> Result<Vec<u8>, FetchError> {
    let too_large = || FetchError::Other(format!("HLS response exceeds {limit} byte limit"));
    if res.content_length().is_some_and(|len| len > limit as u64) {
        return Err(too_large());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| FetchError::Other(format!("HLS read failed: {}", e.without_url())))?
    {
        if chunk.len() > limit - bytes.len() {
            return Err(too_large());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

async fn hls_get(
    client: &crate::outbound::MediaClient,
    url: &str,
    headers: &super::headers::Headers,
    byte_range: Option<(u64, u64)>,
) -> Result<reqwest::Response, FetchError> {
    let mut url = Url::parse(url).map_err(|_| FetchError::Other("invalid HLS URL".into()))?;
    let mut previous = Vec::new();
    loop {
        let mut req = client.get(url.clone());
        for (k, v) in headers.for_url(&url) {
            req = req.header(k, v);
        }
        if let Some(cookie) = super::Cookie::header(&headers.cookies, &url) {
            req = req.header("Cookie", cookie);
        }
        if let Some((start, end)) = byte_range {
            req = req.header(RANGE, format!("bytes={start}-{end}"));
        }
        let res =
            req.send().await.map_err(|e| FetchError::Other(format!("HLS request failed: {e}")))?;
        if res.status().is_success() {
            return Ok(res);
        }
        if !matches!(res.status().as_u16(), 301 | 302 | 303 | 307 | 308) {
            return Err(FetchError::Status(res.status()));
        }
        let location = res
            .headers()
            .get(reqwest::header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .ok_or(FetchError::Status(res.status()))?;
        let next = child_url(&url, location).map_err(FetchError::Other)?;
        previous.push(url);
        client
            .check_hls_redirect(&previous, &next)
            .map_err(|e| FetchError::Other(e.to_string()))?;
        url = next;
    }
}

#[cfg(test)]
#[tokio::test]
async fn redaction_scopes_hls_headers_to_the_initial_origin() {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };
    async fn serve(listener: TcpListener, body: String) -> (bool, bool) {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") && request.len() < 4096 {
            request.push(socket.read_u8().await.unwrap());
        }
        let request = String::from_utf8(request).unwrap();
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        (request.contains("fake-auth-marker"), request.contains("fake-cookie-marker"))
    }
    let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let a = format!("http://{}", first.local_addr().unwrap());
    let b = format!("http://{}", second.local_addr().unwrap());
    let config=serde_json::from_value(serde_json::json!({"approvedOrigins":[{"origin":a,"addresses":["127.0.0.1"]},{"origin":b,"addresses":["127.0.0.1"]}]})).unwrap();
    let ctx = crate::SourceContext::new(std::time::Duration::from_secs(3), &config).unwrap();
    let master = tokio::spawn(serve(
        first,
        format!("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1\n{b}/media.m3u8\n"),
    ));
    let media = tokio::spawn(serve(second, "#EXTM3U\n#EXTINF:1,\na.aac\n#EXT-X-ENDLIST\n".into()));
    let headers = vec![
        ("Authorization".into(), "Bearer fake-auth-marker".into()),
        ("Cookie".into(), "session=fake-cookie-marker".into()),
    ];
    resolve_media_playlist(&ctx.no_redirect, &a, &super::headers::Headers::new(&a, headers), false)
        .await
        .unwrap();
    assert_eq!(master.await.unwrap(), (true, true));
    assert_eq!(media.await.unwrap(), (false, false));
}

#[cfg(test)]
#[tokio::test]
async fn hls_manifest_rejects_more_than_one_mib() {
    let _ = rustls_rustcrypto::provider().install_default();
    let (addr, server) =
        super::tests::hls_fixture(|_| ("a".repeat(1024 * 1024 + 1), "200 OK")).await;
    let client = crate::outbound::MediaClient::fixture_loopback(addr);
    let url = format!("http://{addr}/");
    let result = fetch_text(&client, &url, &Default::default()).await;
    assert!(matches!(result,Err(e) if e.contains("limit")));
    server.abort();
}

#[cfg(test)]
#[tokio::test]
async fn hls_segment_rejects_more_than_eight_mib() {
    let _ = rustls_rustcrypto::provider().install_default();
    let (addr, server) =
        super::tests::hls_fixture(|_| ("a".repeat(8 * 1024 * 1024 + 1), "200 OK")).await;
    let client = crate::outbound::MediaClient::fixture_loopback(addr);
    let url = format!("http://{addr}/");
    let result = fetch_bytes_status(&client, &url, &Default::default(), None).await;
    assert!(matches!(result,Err(FetchError::Other(e)) if e.contains("limit")));
    server.abort();
}

#[cfg(test)]
#[tokio::test]
async fn hls_key_download_stops_after_sixteen_bytes() {
    let _ = rustls_rustcrypto::provider().install_default();
    let (addr, server) = super::tests::hls_fixture(|_| ("a".repeat(17), "200 OK")).await;
    let client = crate::outbound::MediaClient::fixture_loopback(addr);
    let url = format!("http://{addr}/key");
    let result = fetch_key(&client, &url, &Default::default()).await;
    assert!(matches!(result,Err(FetchError::Other(e)) if e.contains("limit")));
    server.abort();
}
