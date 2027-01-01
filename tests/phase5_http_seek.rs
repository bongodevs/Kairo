use std::io::{Read, Seek, SeekFrom};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use axum::http::{HeaderMap, StatusCode, header};
use songbird::input::{Compose, HttpClient, HttpRequest};
use tokio::net::TcpListener;

const DATE: &str = "Sun, 06 Nov 1994 08:49:37 GMT";
const RANGE: &str = "bytes 524288-524291/1048576";

async fn seek(range: Option<&'static str>, tag: &'static str) -> std::io::Result<u64> {
    let date = !tag.starts_with('"');
    let saw_range = Arc::new(AtomicBool::new(false));
    let notified = saw_range.clone();
    let app = axum::Router::new().route(
        "/media",
        axum::routing::get(move |headers: HeaderMap| async move {
            let (span, etag, body) = if let Some(requested) = headers.get(header::RANGE) {
                assert_eq!(requested, "bytes=524288-");
                assert_eq!(
                    headers.get(header::IF_RANGE).unwrap(),
                    if date { DATE } else { "\"original\"" }
                );
                notified.store(true, Ordering::Release);
                (range, tag, "next")
            } else {
                let original = if date { DATE } else { "\"original\"" };
                (Some("bytes 0-3/1048576"), original, "head")
            };
            let mut response = HeaderMap::new();
            if let Some(span) = span {
                response.insert(header::CONTENT_RANGE, span.parse().unwrap());
            }
            response.insert(
                if date { header::LAST_MODIFIED } else { header::ETAG },
                etag.parse().unwrap(),
            );
            if tag == DATE && headers.contains_key(header::RANGE) {
                response.insert(header::ETAG, "\"added\"".parse().unwrap());
            }
            (StatusCode::PARTIAL_CONTENT, response, body)
        }),
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/media?sig=fake-marker", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let _ = rustls_rustcrypto::provider().install_default();
    let client = HttpClient::with_timeout(Duration::from_secs(1)).unwrap();
    let mut request = HttpRequest::with_client_headers(&client, url, Vec::<(&str, &str)>::new());
    let mut stream = request.create_async().await.unwrap().input;
    let result = tokio::task::spawn_blocking(move || {
        let mut head = [0; 4];
        stream.read_exact(&mut head).unwrap();
        assert_eq!(&head, b"head");
        let offset = stream.seek(SeekFrom::Start(524_288))?;
        stream.read_exact(&mut head).unwrap();
        assert_eq!(&head, b"next");
        Ok(offset)
    })
    .await
    .unwrap();
    server.abort();
    assert!(saw_range.load(Ordering::Acquire), "fixture did not receive the requested range");
    result
}

#[tokio::test]
async fn seek_checks_response_bounds_and_representation() {
    assert_eq!(seek(Some(RANGE), "\"original\"").await.unwrap(), 524_288);
    let mut accepted = vec![];
    for (case, range, tag) in [
        ("start", Some("bytes 524289-524292/1048576"), "\"original\""),
        ("end", Some("bytes 524288-524292/1048576"), "\"original\""),
        ("total", Some("bytes 524288-524291/1048577"), "\"original\""),
        ("missing", None, "\"original\""),
        ("modified", Some(RANGE), "Mon, 07 Nov 1994 08:49:37 GMT"),
        ("changed", Some(RANGE), "\"replacement\""),
    ] {
        match seek(range, tag).await {
            Ok(_) => accepted.push(case),
            Err(error) => assert!(!error.to_string().contains("fake-marker")),
        }
    }
    assert!(accepted.is_empty(), "invalid ranges accepted: {accepted:?}");
}

#[tokio::test]
async fn unchanged_last_modified_is_valid_when_an_etag_is_added() {
    assert_eq!(seek(Some(RANGE), DATE).await.unwrap(), 524_288);
}

#[tokio::test]
async fn repeated_truncation_without_progress_stops_after_one_resume() {
    check_truncation(false).await;
}
#[tokio::test]
async fn zero_offset_retry_rejects_ignored_if_range() {
    check_truncation(true).await;
}

async fn check_truncation(full_response: bool) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/media", listener.local_addr().unwrap());
    let (done_tx, mut done_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let mut attempts = 0;
        loop {
            let (mut socket, _) = tokio::select! {
                result=listener.accept()=>result.unwrap(),
                _=&mut done_rx=>break,
            };
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") && request.len() < 4096 {
                request.push(socket.read_u8().await.unwrap());
            }
            attempts += 1;
            if attempts > 1 {
                let request = String::from_utf8(request).unwrap().to_ascii_lowercase();
                assert!(request.contains("range: bytes=0-"));
                assert!(request.contains("if-range: \"original\""));
            }
            if attempts == 2 && full_response {
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nelse",
                    )
                    .await
                    .unwrap();
                continue;
            }
            let status = if attempts > 3 { "500 Error" } else { "206 Partial Content" };
            let headers = format!(
                "HTTP/1.1 {status}\r\nETag: \"original\"\r\nContent-Length: 4\r\nContent-Range: bytes 0-3/4\r\nConnection: close\r\n\r\n"
            );
            socket.write_all(headers.as_bytes()).await.unwrap();
            socket.shutdown().await.unwrap();
        }
        attempts
    });
    let _ = rustls_rustcrypto::provider().install_default();
    let client = HttpClient::with_timeout(Duration::from_secs(1)).unwrap();
    let mut request = HttpRequest::with_client_headers(&client, url, Vec::<(&str, &str)>::new());
    let mut stream = request.create_async().await.unwrap().input;
    let result = tokio::task::spawn_blocking(move || stream.read(&mut [0; 4])).await.unwrap();
    done_tx.send(()).unwrap();
    assert_eq!(server.await.unwrap(), 2);
    assert!(result.is_err());
}

#[tokio::test]
async fn chunked_partial_body_must_match_the_declared_range() {
    let _ = rustls_rustcrypto::provider().install_default();
    let client = HttpClient::with_timeout(Duration::from_secs(1)).unwrap();
    let mut accepted = Vec::new();
    for body in ["abc", "abcd", "abcde"] {
        let app = axum::Router::new().route(
            "/media",
            axum::routing::get(move |headers: HeaderMap| async move {
                let status = if headers.contains_key(header::RANGE) {
                    StatusCode::BAD_GATEWAY
                } else {
                    StatusCode::PARTIAL_CONTENT
                };
                let bytes = futures_util::stream::iter([std::io::Result::Ok(body)]);
                (
                    status,
                    [(header::CONTENT_RANGE, "bytes 0-3/4")],
                    axum::body::Body::from_stream(bytes),
                )
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/media", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let mut request =
            HttpRequest::with_client_headers(&client, url, Vec::<(&str, &str)>::new());
        let mut stream = request.create_async().await.unwrap().input;
        let result =
            tokio::task::spawn_blocking(move || stream.read_to_end(&mut Vec::new())).await.unwrap();
        server.abort();
        if let Ok(count) = result {
            accepted.push(count);
        }
    }
    assert_eq!(accepted, vec![4]);
}
