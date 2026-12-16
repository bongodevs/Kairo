use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::body::Body;
use axum::extract::Query;
use axum::http::{Request, StatusCode};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use des::Des;
use des::cipher::generic_array::GenericArray;
use des::cipher::{BlockEncrypt, KeyInit};
use kairo_core::Millis;
use serde_json::{Map, Value, json};
use tokio::net::TcpListener;
use tower::ServiceExt;

use super::{TEST_PASS, app_body_json};
use crate::app::{AppState, router};
use crate::config::Config;
use crate::sources::jiosaavn::JioSaavnSource;
use crate::sources::jiosaavn::model::{
    ApiTrack, JioSaavnCodec, api_url, build_track, decrypt_media_url,
};

fn encrypt_test_url(url: &str, key: &[u8; 8]) -> String {
    let mut bytes = url.as_bytes().to_vec();
    let padding = 8 - bytes.len() % 8;
    bytes.extend(std::iter::repeat_n(padding as u8, padding));
    let cipher = Des::new(GenericArray::from_slice(key));
    for block in bytes.as_chunks_mut::<8>().0 {
        cipher.encrypt_block(GenericArray::from_mut_slice(block));
    }
    STANDARD.encode(bytes)
}

#[test]
fn query_values_are_percent_encoded() {
    let url = api_url("http://localhost/api.php", "search.getResults", &[("q", "apna bana & le")]);
    assert!(url.contains("__call=search.getResults"));
    assert!(url.contains("q=apna%20bana%20%26%20le"));
    let with_query = api_url("http://localhost/api.php?x=1", "song.getDetails", &[]);
    assert!(with_query.starts_with("http://localhost/api.php?x=1&__call="));
}

#[test]
fn des_urls_round_trip_and_reject_bad_input() {
    let key = *b"testkey8";
    let url = "https://media.example.test/song.mp3";
    assert_eq!(decrypt_media_url(&encrypt_test_url(url, &key), &key).unwrap(), url);
    assert!(decrypt_media_url("not base64!", &key).is_err());
    assert!(decrypt_media_url(&STANDARD.encode([1, 2, 3]), &key).is_err());
}

#[test]
fn metadata_and_preview_tracks_build_expected_plugin_info() {
    let raw: ApiTrack = serde_json::from_value(json!({
        "id": "song-1",
        "title": "Apna &amp; Bana&#039; Le &quot;Mix&quot;",
        "image": "https://c.saavncdn.com/150x150.jpg",
        "perma_url": "https://www.jiosaavn.com/song/apna/song-1",
        "more_info": {
            "duration": "240",
            "album": "Bhediya",
            "album_url": "https://www.jiosaavn.com/album/bhediya/album-1",
            "vlink": "https://media.example.test/preview.mp3",
            "artistMap": {
                "primary_artists": [{
                    "name": "Arijit Singh",
                    "perma_url": "https://www.jiosaavn.com/artist/arijit/artist-1",
                    "image": "https://c.saavncdn.com/150x150-artist.jpg"
                }]
            }
        }
    }))
    .unwrap();
    let track = build_track(raw, true, true).unwrap();
    let info = track.info().unwrap();
    assert_eq!(info.identifier, "song-1");
    assert_eq!(info.title, "Apna & Bana' Le \"Mix\"");
    assert_eq!(info.author, "Arijit Singh");
    assert_eq!(info.length, Some(Millis::new(30_000)));
    assert_eq!(info.artwork_url.as_deref(), Some("https://c.saavncdn.com/500x500.jpg"));
    assert_eq!(track.plugin_info()["isPreview"], true);
    assert_eq!(track.plugin_info()["previewUrl"], "https://media.example.test/preview.mp3");
}

#[tokio::test]
async fn jiosaavn_loadtracks_collections_and_direct_decrypt() {
    let key = *b"testkey8";
    let encrypted = encrypt_test_url("https://aac.saavncdn.com/demo/song_96.mp4", &key);
    let rec_hits = Arc::new(AtomicUsize::new(0));
    let rec_hits_srv = Arc::clone(&rec_hits);

    let mock_api = axum::Router::new().route(
        "/api.php",
        axum::routing::get(move |Query(params): Query<Map<String, Value>>| {
            let encrypted = encrypted.clone();
            let rec_hits_srv = Arc::clone(&rec_hits_srv);
            async move {
                let call = params.get("__call").and_then(Value::as_str).unwrap_or("");
                let kind = params.get("type").and_then(Value::as_str).unwrap_or("");
                match (call, kind) {
                    ("search.getResults", _) => axum::Json(json!({
                        "results": [{
                            "id": "song-99",
                            "song": "Kesariya",
                            "primary_artists": "Arijit Singh",
                            "duration": 268,
                            "perma_url": "https://www.jiosaavn.com/song/kesariya/song-99",
                            "image": "https://c.saavncdn.com/150x150.jpg"
                        }]
                    })),
                    ("webapi.get", "album") => axum::Json(json!({
                        "title": "Demo Album",
                        "list": [{
                            "id": "alb-1",
                            "title": "Track One",
                            "more_info": { "duration": "180" }
                        }]
                    })),
                    ("webapi.get", "playlist") => axum::Json(json!({
                        "title": "Demo Playlist",
                        "list": [{
                            "id": "pl-1",
                            "title": "Playlist Song",
                            "more_info": { "duration": "200" }
                        }]
                    })),
                    ("webapi.get", "artist") => axum::Json(json!({
                        "name": "Arijit Singh",
                        "topSongs": [{
                            "id": "art-1",
                            "title": "Top Track",
                            "more_info": { "duration": "210" }
                        }]
                    })),
                    ("webradio.createEntityStation", _) => {
                        rec_hits_srv.fetch_add(1, Ordering::AcqRel);
                        axum::Json(json!({}))
                    }
                    ("song.getDetails", _) => axum::Json(json!({
                        "song-99": {
                            "encrypted_media_url": encrypted,
                            "320kbps": true,
                            "primary_artists_id": "art-42"
                        }
                    })),
                    ("search.artistOtherTopSongs", _) => axum::Json(json!([
                        { "id": "rec-1", "title": "Rec One", "more_info": { "duration": "190" } }
                    ])),
                    _ => axum::Json(json!({})),
                }
            }
        }),
    );

    let api_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let api_addr = api_listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(api_listener, mock_api).await;
    });

    let mut cfg = Config::defaults();
    cfg.lavalink.server.password = Some(String::from(TEST_PASS));
    cfg.sources.jiosaavn.endpoint = Some(format!("http://{api_addr}/api.php"));
    cfg.sources.jiosaavn.secret_key = Some(String::from("testkey8"));
    let app = router(AppState::from_config(&cfg).await.unwrap());

    for (identifier, expected_type) in [
        ("jssearch%3Akesariya", "search"),
        ("https%3A%2F%2Fwww.jiosaavn.com%2Falbum%2Fdemo%2Fabc", "playlist"),
        ("https%3A%2F%2Fwww.jiosaavn.com%2Fs%2Fplaylist%2Fdemo%2Flist-1", "playlist"),
        ("https%3A%2F%2Fwww.jiosaavn.com%2Fartist%2Farijit%2Fart-42", "playlist"),
        ("jsrec%3Asong-99", "playlist"),
    ] {
        let res = app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/v4/loadtracks?identifier={identifier}"))
                    .header("Authorization", TEST_PASS)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::OK);
        let body = app_body_json(res).await;
        assert_eq!(body["loadType"], expected_type, "identifier {identifier}");
    }
    assert!(rec_hits.load(Ordering::Acquire) >= 1);

    // Direct media URL lookup upgrades 96kbps -> 320kbps.
    let js = JioSaavnSource::from_config(&cfg.sources.jiosaavn, std::time::Duration::from_secs(2))
        .unwrap();
    let media_url = js.resolve_direct_url("song-99").await.unwrap();
    assert_eq!(media_url, "https://aac.saavncdn.com/demo/song_320.mp4");
}

#[test]
fn jiosaavn_codec_presence_is_compiled() {
    assert_eq!(
        <JioSaavnCodec as kairo_core::track::codec::SourceTrackCodec>::source_name(&JioSaavnCodec),
        "jiosaavn"
    );
}
