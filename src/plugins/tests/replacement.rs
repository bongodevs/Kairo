use super::*;
use axum::{Json, Router, extract::Query, routing::get};
use kairo_core::track::codec::TrackCodecs;
use kairo_sources::SearchTypes;
use serde_json::json;
use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

const SONG: &str = "https://www.jiosaavn.com/song/test/id";
const LIST: &str = "https://www.jiosaavn.com/s/playlist/test/id";

#[tokio::test]
async fn invalid_replacement_leaves_builtin_in_place() {
    let dir = Fixture::new();
    let mut cfg = dir.config("");
    cfg.plugin[0].replaces.push("source:jiosaavn".into());
    let (plugins, sources, _) = Plugins::start(&cfg, registry(&cfg)).await.unwrap();
    assert!(plugins.versions.is_empty());
    assert_eq!(sources.source_for_identifier(SONG), Some("jiosaavn"));
    let mut manifest: kairo_plugin_api::Manifest = serde_json::from_value(json!({
        "name":"catalog","version":"1.0.0","sources":[{"name":"jiosaavn","prefixes":["jssearch:"]}]
    }))
    .unwrap();
    assert!(loader::validate(&cfg.plugin[0], &manifest, &sources, &[]).is_ok());
    cfg.kairo.sources = toml::from_str("jiosaavn=false").unwrap();
    assert!(loader::validate(&cfg.plugin[0], &manifest, &registry(&cfg), &[]).is_err());
    manifest.sources[0].name = "spotify".into();
    assert!(loader::validate(&cfg.plugin[0], &manifest, &sources, &[]).is_err());
}

fn encrypted(url: &str) -> String {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use des::{
        Des,
        cipher::{BlockEncrypt, KeyInit},
    };
    let mut bytes = url.as_bytes().to_vec();
    let n = 8 - bytes.len() % 8;
    bytes.extend(std::iter::repeat_n(n as u8, n));
    let cipher = Des::new_from_slice(b"12345678").unwrap();
    for block in bytes.as_chunks_mut::<8>().0 {
        cipher.encrypt_block(block.into());
    }
    STANDARD.encode(bytes)
}

async fn play(reg: &SourceRegistry, codecs: &TrackCodecs, encoded: &str) {
    use songbird::input::codecs::{get_codec_registry, get_probe};
    let track = decode_track(encoded, codecs).unwrap();
    let input = reg.open_input(&track).await.unwrap();
    let mut input = input.make_playable_async(get_codec_registry(), get_probe()).await.unwrap();
    tokio::task::spawn_blocking(move || {
        let parsed = input.parsed_mut().unwrap();
        let packet =
            parsed.pending_packet.take().unwrap_or_else(|| parsed.format.next_packet().unwrap());
        assert!(parsed.decoder.decode(&packet).unwrap().frames() > 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires KAIRO_SOURCES_PLUGIN pointing to the ABI 3.0 sources library"]
async fn jiosaavn_replay() {
    let file = env::var("KAIRO_SOURCES_PLUGIN").unwrap();
    let dir = Fixture::new();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = env::var("REPLAY_PORT")
        .map(|value| value.parse().unwrap())
        .unwrap_or_else(|_| listener.local_addr().unwrap().port());
    let origin = format!("http://127.0.0.1:{port}");
    let media = format!("{origin}/sample.wav");
    let direct = encrypted(&media);
    let details = Arc::new(AtomicUsize::new(0));
    let count = details.clone();
    let api = move |Query(q): Query<HashMap<String, String>>| async move {
        let item = json!({"id":"song1","title":"Fixture","song":"Fixture","primary_artists":"Singer",
            "duration":1,"more_info":{"duration":"1","vlink":media}});
        Json(match q["__call"].as_str() {
            "webapi.get" if q["type"] == "playlist" => {
                json!({"title":"List","list":[item.clone(),item]})
            }
            "webapi.get" => json!({"songs":[item]}),
            "search.getResults" => json!({"results":[item]}),
            "song.getDetails" => {
                assert_eq!(q["pids"], "song1");
                count.fetch_add(1, Ordering::SeqCst);
                json!({"song1":{"encrypted_media_url":direct}})
            }
            _ => panic!("unexpected API call"),
        })
    };
    let router = Router::new().route("/sample.wav", get(sample)).route("/api", get(api));
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let mut cfg: Config = toml::from_str(&format!(
        r#"
        [sources]
        mirrors=["fixture:%QUERY%"]
        [sources.jiosaavn]
        endpoint="{origin}/api"
        secretKey="12345678"
        [[plugin]]
        name="sources"
        replaces=["source:jiosaavn"]
        [plugin.config.jiosaavn]
        endpoint="{origin}/api"
        secretKey="12345678"
        mirror=false
    "#
    ))
    .unwrap();
    cfg.kairo.outbound.media.fixture_port = Some(port);
    cfg.plugins.directory = dir.0.clone();
    cfg.plugin[0].path = Some(file.into());
    cfg.validate().unwrap();
    if let Ok(encoded) = env::var("REPLAY_TRACK") {
        let (plugins, reg, codecs) = Plugins::start(&cfg, registry(&cfg)).await.unwrap();
        assert_eq!(plugins.versions.len(), 1);
        play(&reg, &codecs, &encoded).await;
        plugins.stop().await;
        return;
    }
    let builtin = registry(&cfg);
    let LoadOutcome::Track(old) = builtin.load(SONG).await else { panic!("builtin load") };
    let legacy = encode_track(&old, &TrackCodecs::new()).unwrap().encoded;
    let (plugins, sources, codecs) = Plugins::start(&cfg, registry(&cfg)).await.unwrap();
    assert_eq!(plugins.versions[0].0, "sources");
    assert_eq!(sources.source_names(), builtin.source_names());
    assert_ne!(sources.source_for_identifier("jssearch:"), Some("jiosaavn"));
    assert!(sources.load_search("jssearch:test", SearchTypes::ALL).await.unwrap().is_none());
    play(&sources, &codecs, &legacy).await;
    for query in ["jssearch:test", "jiosaavn:test"] {
        assert!(matches!(sources.load(query).await,LoadOutcome::Search(t) if t.len()==1));
    }
    assert!(matches!(sources.load(LIST).await,LoadOutcome::Playlist(p) if p.tracks().len()==2));
    let LoadOutcome::Track(new) = sources.load(SONG).await else { panic!("plugin load") };
    let fresh = encode_track(&new, &codecs).unwrap().encoded;
    let LoadOutcome::Track(preview) = sources.load(&format!("jsprev:{SONG}")).await else {
        panic!("preview")
    };
    let preview = encode_track(&preview, &codecs).unwrap().encoded;
    play(&sources, &codecs, &preview).await;
    play(&sources, &codecs, &fresh).await;
    assert_eq!(details.load(Ordering::SeqCst), 2);
    plugins.stop().await;
    assert!(matches!(sources.load(SONG).await, LoadOutcome::Error { .. }));
    let replay = fresh.clone();
    let status = tokio::task::spawn_blocking(move || {
        std::process::Command::new(env::current_exe().unwrap())
            .args(["--ignored", "--exact", "plugins::tests::replacement::jiosaavn_replay"])
            .env("REPLAY_PORT", port.to_string())
            .env("REPLAY_TRACK", replay)
            .status()
            .unwrap()
    })
    .await
    .unwrap();
    assert!(status.success());
    assert_eq!(details.load(Ordering::SeqCst), 3);
    for fallback in [false, true] {
        let opts = cfg.plugin[0].config["jiosaavn"].as_table_mut().unwrap();
        opts.insert("mirror".into(), true.into());
        opts.insert("directFallback".into(), fallback.into());
        let (plugins, mut reg, codecs) = Plugins::start(&cfg, registry(&cfg)).await.unwrap();
        assert_eq!(plugins.versions.len(), 1);
        play(&reg, &codecs, &preview).await;
        if fallback {
            play(&reg, &codecs, &fresh).await;
        } else {
            assert!(reg.open_input(&old).await.is_err());
        }
        let mut info = old.info().unwrap().clone();
        info.source_name = "fixture".into();
        reg.register(Box::new(Mirror(
            TrackBuilder::new(old.reference().clone(), info).build(),
            format!("{origin}/sample.wav"),
        )));
        play(&reg, &codecs, &legacy).await;
        plugins.stop().await;
    }
    assert_eq!(details.load(Ordering::SeqCst), 4);
    cfg.plugin.clear();
    let (_, reg, codecs) = Plugins::start(&cfg, registry(&cfg)).await.unwrap();
    for encoded in [legacy, fresh, preview] {
        play(&reg, &codecs, &encoded).await;
    }
    assert_eq!(details.load(Ordering::SeqCst), 6);
    server.abort();
}
