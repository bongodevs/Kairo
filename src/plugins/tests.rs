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
    env::current_exe().unwrap().with_file_name(format!(
        "{}catalog{}",
        env::consts::DLL_PREFIX,
        env::consts::DLL_SUFFIX
    ))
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
    let cfg = dir.config(settings);
    let (plugins, mut sources, codecs) = Plugins::start(&cfg, registry(&cfg)).await.unwrap();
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
    let mut other = manifest.sources[0].clone();
    other.name = "two".into();
    other.hosts = vec!["music.example.org".into()];
    assert!(loader::validate(entry, &manifest, &registry, &[other]).is_err());
}
