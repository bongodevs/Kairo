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

// Same bytes from dev fb13838 and Phase 1b with synthetic metadata.
const LEGACY: &str = "QAAAZgMAB0ZpeHR1cmUADlVua25vd24gYXJ0aXN0AAAAAAAAA+gABXNvbmcxAAAAAAAIamlvc2Fhdm4AAAAAAQAfaHR0cHM6Ly9leGFtcGxlLm9yZy9wcmV2aWV3LndhdgAAAAAAAAAAAA==";
const SONG: &str = "https://www.jiosaavn.com/song/test/id";
const LIST: &str = "https://www.jiosaavn.com/s/playlist/test/id";

#[tokio::test]
async fn missing_jiosaavn_never_probes_http() {
    let dir = Fixture::new();
    let mut cfg = dir.config("");
    cfg.plugin[0].name = "sources".into();
    cfg.plugin[0].path = Some(dir.0.join("missing.kai"));
    let (plugins, mut reg, codecs) = Plugins::start(&cfg, registry(&cfg)).await.unwrap();
    assert!(plugins.versions.is_empty());
    assert!(!reg.source_names().iter().any(|n| n == "jiosaavn"));
    for id in [SONG, LIST, "jssearch:test", "jiosaavn:test", "jsrec:id", "jsprev:jssearch:test"] {
        assert!(
            matches!(reg.load(id).await,LoadOutcome::Error {message,..} if message.contains("sources.kai"))
        );
    }
    for id in
        ["https://www.jiosaavn.com/other", "https://www.jiosaavn.com.example.org/song/test/id"]
    {
        assert_eq!(reg.source_for_identifier(id), Some("http"));
    }
    let track = decode_track(LEGACY, &codecs).unwrap();
    assert_eq!(encode_track(&track, &codecs).unwrap().encoded, LEGACY);
    assert!(reg.open_input(&track).await.err().unwrap().contains("sources.kai"));
    let mut info = track.info().unwrap().clone();
    info.source_name = "fixture".into();
    let candidate = TrackBuilder::new(track.reference().clone(), info).build();
    reg.register(Box::new(Mirror(candidate, String::new())));
    let routes = ["jssearch:%QUERY%".into(), "fixture:%QUERY%".into()];
    let resolved = reg.resolve_mirror(&track, &routes).await.unwrap();
    assert_eq!(resolved.info().unwrap().source_name, "fixture");
}

#[test]
fn only_configured_sources_may_claim_jiosaavn() {
    let dir = Fixture::new();
    let mut cfg = dir.config("");
    let mut manifest:kairo_plugin_api::Manifest=serde_json::from_value(json!({
        "name":"sources","version":"1.0.0","sources":[{"name":"jiosaavn","prefixes":["jssearch:","jsrec:","jsprev:","jiosaavn:"],"hosts":["www.jiosaavn.com"]}]
    })).unwrap();
    cfg.plugin[0].name = "sources".into();
    let valid = |cfg: &Config, m: &kairo_plugin_api::Manifest| {
        loader::validate(&cfg.plugin[0], m, &registry(cfg), &[]).is_ok()
    };
    assert!(!valid(&cfg, &manifest));
    cfg.plugin[0].config = toml::from_str("[jiosaavn]").unwrap();
    assert!(valid(&cfg, &manifest));
    cfg.plugin[0].replaces.push("source:jiosaavn".into());
    assert!(valid(&cfg, &manifest));
    cfg.plugin[0].name = "other".into();
    manifest.name = "other".into();
    assert!(!valid(&cfg, &manifest));
    cfg.plugin[0].replaces.clear();
    manifest.sources[0].name = "other".into();
    assert!(!valid(&cfg, &manifest));
}

#[tokio::test]
async fn invalid_replacement_leaves_builtin_in_place() {
    let dir = Fixture::new();
    let mut cfg = dir.config("");
    cfg.plugin[0].replaces.push("source:bandcamp".into());
    let (plugins, sources, _) = Plugins::start(&cfg, registry(&cfg)).await.unwrap();
    assert!(plugins.versions.is_empty());
    assert!(sources.active_builtin("bandcamp").is_some());
    let manifest = serde_json::from_value(json!({
        "name":"catalog","version":"1.0.0","sources":[{"name":"bandcamp","prefixes":["bcsearch:"]}]
    }))
    .unwrap();
    assert!(loader::validate(&cfg.plugin[0], &manifest, &sources, &[]).is_ok());
    cfg.kairo.sources = toml::from_str("bandcamp=false").unwrap();
    assert!(loader::validate(&cfg.plugin[0], &manifest, &registry(&cfg), &[]).is_err());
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
        [[plugin]]
        name="sources"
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
    let old = decode_track(LEGACY, &TrackCodecs::new()).unwrap();
    let (plugins, sources, codecs) = Plugins::start(&cfg, registry(&cfg)).await.unwrap();
    assert_eq!(plugins.versions[0].0, "sources");
    assert_eq!(sources.source_names()[1], "jiosaavn");
    assert_ne!(sources.source_for_identifier("jssearch:"), Some("jiosaavn"));
    assert!(sources.load_search("jssearch:test", SearchTypes::ALL).await.unwrap().is_none());
    play(&sources, &codecs, LEGACY).await;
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
    let mut info = old.info().unwrap().clone();
    info.source_name = "spotify".into();
    let metadata = TrackBuilder::new(old.reference().clone(), info).build();
    let mirrors = ["jssearch:%QUERY%".into()];
    let resolved = sources.resolve_mirror(&metadata, &mirrors).await.unwrap();
    assert_eq!(resolved.info().unwrap().source_name, "jiosaavn");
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
    cfg.plugin[0].replaces.push("source:jiosaavn".into());
    for fallback in [false, true] {
        let opts = cfg.plugin[0].config["jiosaavn"].as_table_mut().unwrap();
        opts.insert("mirror".into(), true.into());
        opts.insert("directFallback".into(), fallback.into());
        let (plugins, mut reg, codecs) = Plugins::start(&cfg, registry(&cfg)).await.unwrap();
        assert_eq!(plugins.versions.len(), 1);
        assert!(reg.resolve_mirror(&metadata, &mirrors).await.is_err());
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
        play(&reg, &codecs, LEGACY).await;
        plugins.stop().await;
    }
    assert_eq!(details.load(Ordering::SeqCst), 4);
    cfg.kairo.sources = toml::from_str("jiosaavn=false").unwrap();
    let (plugins, reg, _) = Plugins::start(&cfg, registry(&cfg)).await.unwrap();
    assert!(plugins.versions.is_empty());
    assert!(reg.open_input(&old).await.err().unwrap().contains("disabled"));
    cfg.kairo.sources = Default::default();
    cfg.plugin.clear();
    let (_, reg, codecs) = Plugins::start(&cfg, registry(&cfg)).await.unwrap();
    assert!(reg.resolve_mirror(&metadata, &mirrors).await.is_err());
    for encoded in [LEGACY, &fresh, &preview] {
        let track = decode_track(encoded, &codecs).unwrap();
        assert_eq!(encode_track(&track, &codecs).unwrap().encoded, encoded);
        assert!(reg.open_input(&track).await.err().unwrap().contains("sources.kai"));
    }
    assert_eq!(details.load(Ordering::SeqCst), 4);
    server.abort();
}
