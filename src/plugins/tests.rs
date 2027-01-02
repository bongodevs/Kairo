use super::{Plugins, install, loader, runtime::Host};
use crate::{
    config::Config,
    rest::tracks::{decode_track, encode_track},
};
use kairo_core::track::{Track, TrackBuilder};
use kairo_plugin_api::{HttpRequest, host::Http};
use kairo_sources::{AudioSource, LoadOutcome, SourceContext, SourceRegistry};
use songbird::input::Input;
use std::{env, fs, path::PathBuf, time::Duration};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = env::temp_dir().join(format!("kairo-{:x}", getrandom::u64().unwrap()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn config(&self, settings: &str) -> Config {
        let mut config: Config =
            toml::from_str(&format!("[[plugin]]\nname='catalog'\n[plugin.config]\n{settings}"))
                .unwrap();
        config.plugins.directory = self.0.clone();
        config.plugin[0].path = Some(binary());
        config.sources.mirrors = vec!["fixture:%QUERY%".into()];
        config
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn binary() -> PathBuf {
    static CATALOG: std::sync::LazyLock<PathBuf> = std::sync::LazyLock::new(|| {
        let path = env::current_exe().unwrap().with_file_name(catalog_name());
        // Cargo can omit the unlinked cdylib beside the test executable.
        if path.is_file() { path } else { build_catalog(".", "target/catalog-test") }
    });
    CATALOG.clone()
}

fn catalog_name() -> String {
    format!("{}catalog{}", env::consts::DLL_PREFIX, env::consts::DLL_SUFFIX)
}

fn build_catalog(workspace: &str, target: &str) -> PathBuf {
    let target = env::current_dir().unwrap().join(target);
    let build = std::process::Command::new(env!("CARGO"))
        .current_dir(workspace)
        .args(["build", "--locked", "-p", "catalog", "--target-dir"])
        .arg(&target)
        .status()
        .unwrap();
    assert!(build.success(), "catalog build failed in {workspace}");
    target.join("debug").join(catalog_name())
}

fn registry(config: &Config) -> SourceRegistry {
    SourceRegistry::with_media(
        &config.kairo.sources,
        &config.sources,
        &config.lyrics,
        Duration::from_secs(1),
        &config.kairo.outbound.media,
    )
    .unwrap()
}

#[tokio::test]
async fn absent_directory_keeps_builtins_only() {
    let dir = Fixture::new();
    let mut config = Config::default();
    config.plugins.directory = dir.0.join("missing");
    let sources = registry(&config);
    let names = sources.source_names();
    let (plugins, sources, _) = Plugins::start(&config, sources).await.unwrap();
    assert!(plugins.versions.is_empty());
    assert_eq!(sources.source_names(), names);
    assert!(!config.plugins.directory.exists());
}

struct Mirror(Track);
#[async_trait::async_trait]
impl AudioSource for Mirror {
    fn name(&self) -> &str {
        "fixture"
    }
    fn can_handle(&self, id: &str) -> bool {
        id.starts_with("fixture:")
    }
    async fn load(&self, _: &str, _: &SourceContext) -> LoadOutcome {
        LoadOutcome::Track(self.0.make_clone())
    }
    async fn open(&self, _: &Track, ctx: &SourceContext) -> Result<Input, String> {
        Ok(ctx.http_input("https://example.org/mirror"))
    }
}

async fn playback(settings: &str, id: &str, mirror: bool) -> Result<Input, String> {
    let dir = Fixture::new();
    open_catalog(&dir.config(settings), id, mirror).await
}

async fn open_catalog(cfg: &Config, id: &str, mirror: bool) -> Result<Input, String> {
    let (plugins, mut sources, codecs) = Plugins::start(cfg, registry(cfg)).await.unwrap();
    assert_eq!(plugins.versions[0].0, "catalog");
    let LoadOutcome::Track(track) = sources.load(id).await else {
        panic!("expected catalog track")
    };
    let encoded = encode_track(&track, &codecs).unwrap().encoded;
    let track = decode_track(&encoded, &codecs).unwrap();
    assert_eq!(track.plugin_info().get("isPreview").is_some(), id == "catalog:preview");
    if mirror {
        let mut info = track.info().unwrap().clone();
        info.source_name = "fixture".into();
        sources
            .register(Box::new(Mirror(TrackBuilder::new(track.reference().clone(), info).build())));
    }
    let result = sources.open_input(&track).await;
    plugins.stop().await;
    assert!(matches!(sources.load(id).await, LoadOutcome::Error { .. }));
    result
}

#[tokio::test]
async fn direct_round_trip() {
    playback("mirror=false", "catalog:full", false).await.unwrap();
}
#[tokio::test]
async fn preview_skips_mirror_and_plugin_open() {
    playback("mirror=true\nurl='file:///invalid'", "catalog:preview", false).await.unwrap();
}
#[tokio::test]
async fn full_track_prefers_mirror() {
    playback("mirror=true\ndirectFallback=true\nurl='file:///invalid'", "catalog:full", true)
        .await
        .unwrap();
}
#[tokio::test]
async fn fallback_requires_opt_in_and_valid_url() {
    assert!(playback("mirror=true", "catalog:full", false).await.is_err());
    playback("mirror=true\ndirectFallback=true", "catalog:full", false).await.unwrap();
    for config in ["mirror=false", "mirror=true\ndirectFallback=true"] {
        assert!(
            playback(&format!("{config}\nurl='http://127.0.0.1/private'"), "catalog:full", false)
                .await
                .is_err()
        );
    }
}

#[test]
fn scanning_and_staging() {
    let dir = Fixture::new();
    let mut cfg = dir.config("");
    let path = dir.0.join("catalog.kai");
    fs::copy(binary(), &path).unwrap();
    cfg.plugin[0].enabled = false;
    assert!(install::discover(&cfg).unwrap().is_empty());
    cfg.plugin.clear();
    let discovered = install::discover(&cfg).unwrap();
    assert_eq!(discovered.len(), 1);
    let candidate = &discovered[0];
    assert!(
        candidate.scanned && candidate.entry.grants("http") && !candidate.entry.grants("filters")
    );
    let staged = install::stage(&dir.0, candidate).unwrap();
    assert!(install::stage(&dir.0, candidate).err().unwrap().to_string().contains("quarantined"));
    fs::remove_file(staged.marker).unwrap();
    fs::write(staged.path, b"corrupt").unwrap();
    assert!(install::stage(&dir.0, candidate).err().unwrap().to_string().contains("checksum"));
}

#[test]
fn cached_release_must_match_lock() {
    let _ = rustls_rustcrypto::provider().install_default();
    let dir = Fixture::new();
    let mut cfg = dir.config("");
    let entry = &mut cfg.plugin[0];
    entry.path = None;
    entry.repo = Some("test/repo".into());
    entry.tag = Some("v1".into());
    let hash = "a".repeat(64);
    let key = format!("test/repo/v1/catalog-{}-{}.kai", env::consts::OS, env::consts::ARCH);
    fs::write(dir.0.join("plugins.lock"), format!("{{\"{key}\":\"{hash}\"}}")).unwrap();
    let cache = dir.0.join(".downloads");
    fs::create_dir(&cache).unwrap();
    fs::write(cache.join(hash), b"corrupt").unwrap();
    let candidates = install::discover(&cfg).unwrap();
    assert!(install::stage(&dir.0, &candidates[0]).err().unwrap().to_string().contains("checksum"));
}

#[tokio::test]
async fn http_requires_permission_and_has_its_own_deadline() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let cfg: Config = toml::from_str(&format!(
        "[[kairo.outbound.media.approvedOrigins]]\norigin='{url}'\naddresses=['127.0.0.1']"
    ))
    .unwrap();
    let mut host = Host { client: None, timeout: Duration::from_millis(30) };
    let request = || HttpRequest {
        url: url.clone(),
        method: "GET".into(),
        headers: Default::default(),
        body: None,
    };
    assert_eq!(host.send(request()).await.err().unwrap(), "HTTP capability denied");
    host.client = Some(registry(&cfg).media_client().clone());
    assert_eq!(host.send(request()).await.err().unwrap(), "HTTP timeout");
}

#[test]
fn rejects_reserved_names_and_overlapping_claims() {
    let cfg = Fixture::new().config("");
    let registry = registry(&cfg);
    let mut manifest: kairo_plugin_api::Manifest = serde_json::from_value(serde_json::json!({
        "name":"catalog","version":"1.0.0",
        "sources":[{"name":"local","hosts":["example.org"]}]
    }))
    .unwrap();
    let entry = &cfg.plugin[0];
    assert!(loader::validate(entry, &manifest, &registry, &[]).is_err());
    manifest.sources[0].name = "one".into();
    manifest.requires.push("filters".into());
    assert!(loader::validate(entry, &manifest, &registry, &[]).is_err());
    manifest.requires.clear();
    let mut other = manifest.sources[0].clone();
    other.name = "two".into();
    other.hosts = vec!["music.example.org".into()];
    assert!(loader::validate(entry, &manifest, &registry, &[other]).is_err());
}

#[tokio::test]
async fn frozen_abi_3_0_load_open_and_shutdown() {
    use sha2::{Digest, Sha256};
    let dir = Fixture::new();
    let plugin = tokio::task::spawn_blocking(|| {
        // Use a standalone lockfile and target so Cargo cannot reuse the current SDK.
        build_catalog("examples/catalog/abi-3.0", "target/abi-3.0")
    })
    .await
    .unwrap();
    let digest = || Sha256::digest(fs::read(&plugin).unwrap());
    let before = digest();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let mut cfg = dir.config(&format!("url='{origin}/sample.wav'"));
    cfg.plugin[0].path = Some(plugin.clone());
    cfg.kairo.outbound.media.approved_origins.push(kairo_sources::outbound::MediaOrigin {
        origin,
        addresses: vec!["127.0.0.1".to_owned().try_into().unwrap()],
    });
    let input = open_catalog(&cfg, "catalog:full", false).await.unwrap();
    verify_audio_request(listener, input).await;
    assert_eq!(before, digest());
}

#[tokio::test]
async fn release_download_verifies_before_publishing() {
    use axum::{
        Router,
        body::{Body, Bytes},
        extract::Path,
        http::StatusCode,
        response::IntoResponse,
        routing::get,
    };
    use sha2::{Digest, Sha256};
    let _ = rustls_rustcrypto::provider().install_default();
    let bytes = Bytes::from(fs::read(binary()).unwrap());
    let checksum = format!("{:x}", Sha256::digest(&bytes));
    let asset = format!("catalog-{}-{}.kai", env::consts::OS, env::consts::ARCH);
    let router = Router::new().route(
        "/org/repo/releases/download/{tag}/{asset}",
        get(move |Path((tag, file)): Path<(String, String)>| async move {
            if file == format!("{asset}.sha256") {
                return match tag.as_str() {
                    "bad" => "0".repeat(64).into_response(),
                    "unsigned" => StatusCode::NOT_FOUND.into_response(),
                    _ => format!("{checksum}  {asset}\n").into_response(),
                };
            }
            assert_eq!(file, asset);
            match tag.as_str() {
                "missing" => StatusCode::NOT_FOUND.into_response(),
                "large" => {
                    let chunk = Bytes::from(vec![0; 65536]);
                    let chunks = (0..=install::MAX_ASSET / chunk.len())
                        .map(move |_| Ok::<_, std::io::Error>(chunk.clone()));
                    Body::from_stream(futures_util::stream::iter(chunks)).into_response()
                }
                _ => bytes.into_response(),
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let result = tokio::task::spawn_blocking(move || {
        let dir = Fixture::new();
        let client =
            reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(15)).build().unwrap();
        let fetch = |tag| install::release(&dir.0, "catalog", "org/repo", tag, &origin, &client);
        for (tag, reason) in [
            ("bad", "checksum mismatch"),
            ("large", "too large"),
            ("missing", "404"),
            ("unsigned", "404"),
        ] {
            let err = fetch(tag).err().unwrap();
            assert!(err.to_string().contains(reason), "{tag}: {err}");
            assert!(!dir.0.join("plugins.lock").exists());
            assert_eq!(dir.0.join(".downloads").read_dir().unwrap().count(), 0);
        }
        let asset = fetch("good").unwrap();
        assert_eq!(asset, fs::read(binary()).unwrap());
        let lock = fs::read_to_string(dir.0.join("plugins.lock")).unwrap();
        assert!(lock.contains(&format!("{:x}", Sha256::digest(&asset))));
        assert_eq!(fetch("good").unwrap(), asset);
    })
    .await;
    server.abort();
    let _ = server.await;
    result.unwrap();
}

async fn verify_audio_request(listener: tokio::net::TcpListener, input: Input) {
    use songbird::input::codecs::{get_codec_registry, get_probe};
    let router = axum::Router::new().route(
        "/sample.wav",
        axum::routing::get(|| async {
            // One second of silence, mono 8 kHz signed PCM.
            let mut wav = b"RIFF".to_vec();
            wav.extend(16_036u32.to_le_bytes());
            wav.extend(b"WAVEfmt ");
            wav.extend(16u32.to_le_bytes());
            for n in [1u16, 1, 8000, 0, 16000, 0, 2, 16] {
                wav.extend(n.to_le_bytes())
            }
            wav.extend(b"data");
            wav.extend(16_000u32.to_le_bytes());
            wav.resize(16_044, 0);
            ([("content-type", "audio/wav")], wav)
        }),
    );
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let parsed = input.make_playable_async(get_codec_registry(), get_probe()).await;
    task.abort();
    let _ = task.await;
    parsed.unwrap();
}
