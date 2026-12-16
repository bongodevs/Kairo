use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use des::Des;
use des::cipher::generic_array::GenericArray;
use des::cipher::{BlockEncrypt, KeyInit};
use kairo_core::Millis;
use kairo_core::track::codec::SourceTrackCodec;
use serde_json::json;

use super::codec::JioSaavnCodec;
use super::model::{ApiTrack, api_url, build_track, decrypt_media_url};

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

#[test]
fn jiosaavn_codec_presence_is_compiled() {
    assert_eq!(<JioSaavnCodec as SourceTrackCodec>::source_name(&JioSaavnCodec), "jiosaavn");
}
