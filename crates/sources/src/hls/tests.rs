use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use songbird::input::Compose;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::LiveHlsInput;

fn ts_audio_packet(payload: &[u8]) -> Vec<u8> {
    let mut pkt = vec![0xFFu8; 188];
    pkt[0] = 0x47;
    pkt[1] = 0x40;
    pkt[2] = 0x21;
    pkt[3] = 0x10;
    pkt[4..13].copy_from_slice(&[0x00, 0x00, 0x01, 0xC0, 0x00, 0x00, 0x80, 0x00, 0x00]);
    pkt[13..13 + payload.len()].copy_from_slice(payload);
    pkt
}

#[tokio::test]
async fn live_hls_polls_master_and_demuxes_ts_audio() {
    let _ = rustls_rustcrypto::provider().install_default();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let polls = Arc::new(AtomicUsize::new(0));
    let server_polls = Arc::clone(&polls);

    let srv = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else { break };
            let polls = Arc::clone(&server_polls);
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.split_whitespace().nth(1).unwrap_or("/");
                let (ct, body): (&str, Vec<u8>) = match path {
                    "/master.m3u8" => (
                        "application/vnd.apple.mpegurl",
                        format!(
                            "#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",DEFAULT=YES,URI=\"http://{addr}/audio.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=999,AUDIO=\"a\"\nhttp://{addr}/video.m3u8\n"
                        )
                        .into_bytes(),
                    ),
                    "/audio.m3u8" => {
                        let idx = polls.fetch_add(1, Ordering::AcqRel);
                        let m3u8 = if idx == 0 {
                            format!(
                                "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:1.0,\nhttp://{addr}/seg1.ts\n"
                            )
                        } else {
                            format!(
                                "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:1\n#EXTINF:1.0,\nhttp://{addr}/seg1.ts\n#EXTINF:1.0,\nhttp://{addr}/seg2.ts\n#EXT-X-ENDLIST\n"
                            )
                        };
                        ("application/vnd.apple.mpegurl", m3u8.into_bytes())
                    }
                    "/seg1.ts" => ("video/mp2t", ts_audio_packet(b"ABCD")),
                    "/seg2.ts" => ("video/mp2t", ts_audio_packet(b"EFGH")),
                    _ => ("text/plain", b"not found".to_vec()),
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });

    let mut input = LiveHlsInput::new(
        crate::outbound::MediaClient::fixture_loopback(addr),
        format!("http://{addr}/master.m3u8"),
        vec![],
    );
    let mut stream = input.create_async().await.unwrap();
    assert!(!stream.input.is_seekable());

    let (byte_len, out) = tokio::task::spawn_blocking(move || {
        let byte_len = stream.input.byte_len();
        let mut out = Vec::new();
        std::io::Read::read_to_end(&mut stream.input, &mut out).unwrap();
        (byte_len, out)
    })
    .await
    .unwrap();
    assert_eq!(byte_len, None);
    assert!(out.starts_with(b"ABCD"));
    assert!(out.windows(4).any(|w| w == b"EFGH"));
    srv.abort();
}

pub(super) async fn hls_fixture(
    respond: impl Fn(&str) -> (String, &'static str) + Send + 'static,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncBufReadExt, BufReader};

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let worker = tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let mut socket = BufReader::new(socket);
            let mut request = String::new();
            loop {
                let mut line = String::new();
                if socket.read_line(&mut line).await.unwrap() == 0 || line == "\r\n" {
                    break;
                }
                request.push_str(&line);
            }
            let (body, status) = respond(&request);
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = socket.get_mut().write_all(response.as_bytes()).await;
        }
    });
    (addr, worker)
}
async fn read_hls(mut input: impl Compose) -> Vec<u8> {
    let mut stream = input.create_async().await.unwrap();
    tokio::task::spawn_blocking(move || {
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut stream.input, &mut bytes).unwrap();
        bytes
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn live_emits_later_byte_ranges_of_the_same_segment_uri() {
    let _ = rustls_rustcrypto::provider().install_default();
    let (addr, server) = hls_fixture({
        let polls = AtomicUsize::new(0);
        move |request| {
            let path = request.split_whitespace().nth(1).unwrap();
            match path {
                "/audio.m3u8" if polls.fetch_add(1, Ordering::Relaxed) == 0 => (
                    concat!(
                        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:10\n",
                        "#EXTINF:1,\n#EXT-X-BYTERANGE:4@0\nstream.aac\n"
                    )
                    .into(),
                    "200 OK",
                ),
                "/audio.m3u8" => (
                    concat!(
                        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:11\n",
                        "#EXTINF:1,\n#EXT-X-BYTERANGE:4@4\nstream.aac\n#EXT-X-ENDLIST\n"
                    )
                    .into(),
                    "200 OK",
                ),
                "/stream.aac" if request.contains("bytes=0-3") => {
                    ("ABCD".into(), "206 Partial Content\r\nContent-Range: bytes 0-3/8")
                }
                "/stream.aac" if request.contains("bytes=4-7") => {
                    ("EFGH".into(), "206 Partial Content\r\nContent-Range: bytes 4-7/8")
                }
                _ => (String::new(), "404 Not Found"),
            }
        }
    })
    .await;
    let input = LiveHlsInput::new(
        crate::outbound::MediaClient::fixture_loopback(addr),
        format!("http://{addr}/audio.m3u8"),
        Vec::new(),
    );
    let output = read_hls(input).await;
    server.abort();
    assert_eq!(output, b"ABCDEFGH");
}

#[tokio::test]
async fn vod_emits_each_init_map_before_its_segment() {
    let _ = rustls_rustcrypto::provider().install_default();
    let (addr, server) = hls_fixture(|request| {
        let body = match request.split_whitespace().nth(1).unwrap() {
            "/audio.m3u8" => concat!(
                "#EXTM3U\n#EXT-X-VERSION:6\n#EXT-X-TARGETDURATION:1\n",
                "#EXT-X-MAP:URI=\"init1.mp4\"\n#EXTINF:1,\nsegment1.m4s\n#EXT-X-DISCONTINUITY\n",
                "#EXT-X-MAP:URI=\"init2.mp4\"\n#EXTINF:1,\nsegment2.m4s\n#EXT-X-ENDLIST\n"
            ),
            "/init1.mp4" => "INIT1",
            "/init2.mp4" => "INIT2",
            "/segment1.m4s" => "PART1",
            "/segment2.m4s" => "PART2",
            _ => return (String::new(), "404 Not Found"),
        };
        (body.into(), "200 OK")
    })
    .await;
    let input = super::VodHlsInput::new(
        crate::outbound::MediaClient::fixture_loopback(addr),
        format!("http://{addr}/audio.m3u8"),
        Vec::new(),
    );
    let output = read_hls(input).await;
    server.abort();
    assert_eq!(output, b"INIT1PART1INIT2PART2");
}

#[tokio::test]
async fn ranges_reject_ignored_mismatched_and_short_responses() {
    let _ = rustls_rustcrypto::provider().install_default();
    let (addr, server) = hls_fixture(|request| match request.split_whitespace().nth(1).unwrap() {
        "/ignored" => ("ABCDEFGH".into(), "200 OK"),
        "/mismatch" => ("ABCD".into(), "206 Partial Content\r\nContent-Range: bytes 0-3/8"),
        "/short" => ("EF".into(), "206 Partial Content\r\nContent-Range: bytes 4-7/8"),
        _ => unreachable!(),
    })
    .await;
    let client = crate::outbound::MediaClient::fixture_loopback(addr);
    let mut accepted = Vec::new();
    for path in ["ignored", "mismatch", "short"] {
        let url = format!("http://{addr}/{path}");
        match super::playlist::fetch_bytes_status(&client, &url, &Default::default(), Some((4, 7)))
            .await
        {
            Ok(_) => accepted.push(path),
            Err(e) => assert!(e.into_string().contains("range")),
        }
    }
    server.abort();
    assert!(accepted.is_empty(), "accepted {accepted:?}");
}
