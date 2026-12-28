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

    let mut input =
        LiveHlsInput::new(reqwest::Client::new(), format!("http://{addr}/master.m3u8"), vec![]);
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
