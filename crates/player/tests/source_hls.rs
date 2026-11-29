use std::time::Duration;

use kairo_core::track::SourceData;

use super::*;
use crate::source::test_support::{Reply, Server, assert_track, request_path};
use crate::source::{SourceReference, Sources};

#[tokio::test]
async fn hls_mpeg_ts_is_loaded_through_the_adts_decoder() {
    let server = Server::serve(|request, _| match request_path(request) {
        "/live.m3u8" => Reply::ok(
            "application/vnd.apple.mpegurl",
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=128000\nmedia.m3u8\n",
        ),
        "/media.m3u8" => Reply::ok(
            "application/vnd.apple.mpegurl",
            "#EXTM3U\n#EXTINF:1,segment\nsegment.ts\n#EXT-X-ENDLIST\n",
        ),
        "/segment.ts" | "/direct.ts" => Reply::ok("video/mp2t", crate::test_mpegts::mpeg_ts_adts()),
        _ => Reply::status(404),
    })
    .await;

    let mut sources = Sources::new().with_probe(crate::test_audio_probe::audio_probe());
    sources.register(HttpSource::new().expect("HTTP source")).expect("register");
    let outcome = tokio::time::timeout(
        Duration::from_secs(3),
        sources.load(SourceReference::new(server.url("live.m3u8"))),
    )
    .await
    .expect("HLS load timeout");
    let track = assert_track(outcome);
    let info = track.info().expect("track info");
    assert!(info.is_stream);
    assert_eq!(info.author, crate::test_mpegts::service_author());
    assert_eq!(info.title, crate::test_mpegts::service_title());
    assert!(matches!(
        track.source_data(),
        SourceData::Probe { name, .. } if name == "aac"
    ));
    assert!(server.seen().len() >= 3);

    let direct = tokio::time::timeout(
        Duration::from_secs(3),
        sources.load(SourceReference::new(server.url("direct.ts"))),
    )
    .await
    .expect("MPEG-TS load timeout");
    let track = assert_track(direct);
    assert!(matches!(
        track.source_data(),
        SourceData::Probe { name, .. } if name == "aac"
    ));
    let info = track.info().expect("direct track info");
    assert_eq!(info.author, crate::test_mpegts::service_author());
    assert_eq!(info.title, crate::test_mpegts::service_title());

    let _ = server.finish().await;
}

#[tokio::test]
async fn hls_open_with_headers_keeps_custom_headers_for_playlists_and_segments() {
    let server = Server::serve(|request, _| match request_path(request) {
        "/live.m3u8" => Reply::ok(
            "application/vnd.apple.mpegurl",
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=128000\nmedia.m3u8\n",
        ),
        "/media.m3u8" => Reply::ok(
            "application/vnd.apple.mpegurl",
            "#EXTM3U\n#EXTINF:1,segment\nsegment.ts\n#EXT-X-ENDLIST\n",
        ),
        "/segment.ts" => Reply::ok("video/mp2t", crate::test_mpegts::mpeg_ts_adts()),
        _ => Reply::status(404),
    })
    .await;

    let source = HttpSource::new().expect("HTTP source");
    let headers = vec![(String::from("x-custom-auth"), String::from("hls-secret"))];
    let mut opened = source
        .open_with_headers(SourceReference::new(server.url("live.m3u8")), &headers)
        .await
        .expect("open")
        .expect("opened");
    let mut buf = [0u8; 64];
    let read = opened.read(&mut buf).await.expect("read hls audio");
    assert!(read > 0);

    let seen = server.finish().await;
    assert_eq!(seen.len(), 3, "master, media, and segment requests");
    for req in seen {
        assert!(
            req.to_ascii_lowercase().contains("x-custom-auth: hls-secret"),
            "HLS sub-request dropped custom header: {req}"
        );
    }
}

#[tokio::test]
async fn hls_open_with_headers_drops_custom_headers_after_cross_origin_redirect() {
    let target = Server::serve(|request, _| match request_path(request) {
        "/live.m3u8" => Reply::ok(
            "application/vnd.apple.mpegurl",
            "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=128000\nmedia.m3u8\n",
        ),
        "/media.m3u8" => Reply::ok(
            "application/vnd.apple.mpegurl",
            "#EXTM3U\n#EXTINF:1,segment\nsegment.ts\n#EXT-X-ENDLIST\n",
        ),
        "/segment.ts" => Reply::ok("video/mp2t", crate::test_mpegts::mpeg_ts_adts()),
        _ => Reply::status(404),
    })
    .await;
    let target_url = target.url("live.m3u8");
    let origin = Server::serve(move |request, _| match request_path(request) {
        "/start.m3u8" => Reply::status(302).header("Location", target_url.clone()),
        _ => Reply::status(404),
    })
    .await;

    let source = HttpSource::new().expect("HTTP source");
    let headers = vec![(String::from("X-Api-Key"), String::from("hls-secret"))];
    let mut opened = source
        .open_with_headers(SourceReference::new(origin.url("start.m3u8")), &headers)
        .await
        .expect("open")
        .expect("opened");
    let mut buf = [0u8; 64];
    let read = opened.read(&mut buf).await.expect("read hls audio");
    assert!(read > 0);

    let origin_seen = origin.finish().await;
    assert_eq!(origin_seen.len(), 1);
    assert!(
        origin_seen[0].to_ascii_lowercase().contains("x-api-key: hls-secret"),
        "{}",
        origin_seen[0]
    );

    let target_seen = target.finish().await;
    assert_eq!(target_seen.len(), 3, "redirected master, media, and segment requests");
    for (idx, req) in target_seen.iter().enumerate() {
        assert!(
            !req.to_ascii_lowercase().contains("x-api-key"),
            "cross-origin HLS request #{idx} leaked X-Api-Key: {req}"
        );
    }
}

#[tokio::test]
async fn hls_open_with_headers_drops_custom_headers_for_cross_origin_playlist_targets() {
    let target = Server::serve(|request, _| match request_path(request) {
        "/media.m3u8" => Reply::ok(
            "application/vnd.apple.mpegurl",
            "#EXTM3U\n#EXTINF:1,segment\nsegment.ts\n#EXT-X-ENDLIST\n",
        ),
        "/segment.ts" => Reply::ok("video/mp2t", crate::test_mpegts::mpeg_ts_adts()),
        _ => Reply::status(404),
    })
    .await;
    let media_url = target.url("media.m3u8");
    let origin = Server::serve(move |request, _| match request_path(request) {
        "/live.m3u8" => Reply::ok(
            "application/vnd.apple.mpegurl",
            &format!("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=128000\n{media_url}\n"),
        ),
        _ => Reply::status(404),
    })
    .await;

    let source = HttpSource::new().expect("HTTP source");
    let headers = vec![(String::from("X-Api-Key"), String::from("hls-secret"))];
    let mut opened = source
        .open_with_headers(SourceReference::new(origin.url("live.m3u8")), &headers)
        .await
        .expect("open")
        .expect("opened");
    let mut buf = [0u8; 64];
    let read = opened.read(&mut buf).await.expect("read hls audio");
    assert!(read > 0);

    let origin_seen = origin.finish().await;
    assert_eq!(origin_seen.len(), 1);
    assert!(
        origin_seen[0].to_ascii_lowercase().contains("x-api-key: hls-secret"),
        "{}",
        origin_seen[0]
    );

    let target_seen = target.finish().await;
    assert_eq!(target_seen.len(), 2, "cross-origin media and segment requests");
    for (idx, req) in target_seen.iter().enumerate() {
        assert!(
            !req.to_ascii_lowercase().contains("x-api-key"),
            "cross-origin HLS target #{idx} leaked X-Api-Key: {req}"
        );
    }
}
