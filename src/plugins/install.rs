use crate::config::{Config, Plugin, valid_name};
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    env::consts::{ARCH, OS},
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::runtime::Handle;

pub(super) const MAX_ASSET: usize = 32 * 1024 * 1024;

pub(super) struct Candidate {
    pub entry: Plugin,
    pub path: PathBuf,
    pub scanned: bool,
}

pub(super) fn discover(config: &Config) -> Result<Vec<Candidate>> {
    let dir = &config.plugins.directory;
    let mut candidates = Vec::new();
    let mut reserved = HashSet::new();
    for entry in &config.plugin {
        let path = entry.path.clone().unwrap_or_else(|| dir.join(format!("{}.kai", entry.name)));
        if config.plugins.auto_scan
            && let Ok(real) = path.canonicalize()
        {
            reserved.insert(real);
        }
        if entry.enabled {
            candidates.push(Candidate { entry: entry.clone(), path, scanned: false });
        }
    }
    if !config.plugins.auto_scan {
        return Ok(candidates);
    }
    let files = match dir.read_dir() {
        Ok(files) => files,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(candidates),
        Err(e) => return Err(e.into()),
    };
    let start = candidates.len();
    for file in files {
        let file = file?;
        let path = file.path();
        if path.extension().is_none_or(|e| e != "kai") || !file.file_type()?.is_file() {
            continue;
        }
        let Some(name) = path.file_stem().and_then(|s| s.to_str()).filter(|s| valid_name(s)) else {
            continue;
        };
        if config.plugin.iter().any(|e| e.name == name) || reserved.contains(&path.canonicalize()?)
        {
            continue;
        }
        let entry = Plugin {
            name: name.into(),
            enabled: true,
            path: None,
            repo: None,
            tag: None,
            replaces: Vec::new(),
            config: Default::default(),
            capabilities: Some(vec!["sources".into(), "http".into()]),
        };
        candidates.push(Candidate { entry, path, scanned: true });
    }
    candidates[start..].sort_by(|a, b| a.path.cmp(&b.path));
    Ok(candidates)
}

pub(super) struct Staged {
    pub path: PathBuf,
    pub marker: PathBuf,
}

pub(super) fn stage(dir: &Path, candidate: &Candidate) -> Result<Staged> {
    let name = &candidate.entry.name;
    let bytes = match (&candidate.entry.repo, &candidate.entry.tag) {
        (Some(repo), Some(tag)) => {
            let client = reqwest::Client::builder()
                .https_only(true)
                .timeout(Duration::from_secs(120))
                .build()?;
            release(dir, name, repo, tag, "https://github.com", &client)?
        }
        _ => read(&candidate.path, MAX_ASSET)?,
    };
    let hash = digest(&bytes);
    if candidate.scanned {
        tracing::warn!(file = %candidate.path.display(), sha256 = %hash, "unpinned plugin discovered");
    }
    check_target(&bytes)?;
    let run = dir.join(".run");
    fs::create_dir_all(&run)?;
    let path = run.join(format!("{name}-{hash}.kai"));
    if path.try_exists()? {
        ensure!(
            !path.is_symlink() && digest(&read(&path, MAX_ASSET)?) == hash,
            "staged checksum mismatch"
        );
    } else {
        publish(&path, &bytes)?;
    }
    let marker = path.with_extension("starting");
    ensure!(!marker.try_exists()?, "plugin build quarantined after interrupted startup");
    File::create_new(&marker)?;
    Ok(Staged { path, marker })
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn read(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let file = File::open(path).with_context(|| format!("read {}", path.display()))?;
    ensure!(file.metadata()?.is_file(), "expected regular file");
    let mut bytes = Vec::new();
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "plugin file too large");
    Ok(bytes)
}

fn publish(path: &Path, bytes: &[u8]) -> Result<()> {
    let temp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&temp)?;
    let result = file.write_all(bytes).and_then(|_| file.sync_all());
    drop(file);
    if let Err(e) = result.and_then(|_| fs::rename(&temp, path)) {
        let _ = fs::remove_file(temp);
        return Err(e.into());
    }
    Ok(())
}

pub(super) fn release(
    dir: &Path,
    name: &str,
    repo: &str,
    tag: &str,
    origin: &str,
    client: &reqwest::Client,
) -> Result<Vec<u8>> {
    let cache = dir.join(".downloads");
    fs::create_dir_all(&cache)?;
    let lock = dir.join("plugins.lock");
    let mut pins: BTreeMap<String, String> = if lock.try_exists()? {
        serde_json::from_slice(&read(&lock, 1024 * 1024)?)?
    } else {
        BTreeMap::new()
    };
    let asset = format!("{name}-{OS}-{ARCH}.kai");
    let key = format!("{repo}/{tag}/{asset}");
    let expected = pins.get(&key);
    if let Some(hash) = expected {
        ensure!(
            hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid lock digest"
        );
        let path = cache.join(hash);
        if path.try_exists()? {
            let bytes = read(&path, MAX_ASSET)?;
            ensure!(&digest(&bytes) == hash, "cached checksum mismatch");
            return Ok(bytes);
        }
    }
    let url = format!("{origin}/{repo}/releases/download/{tag}/{asset}");
    let bytes =
        Handle::try_current()?.block_on(download(client, &url, expected.map(String::as_str)))?;
    check_target(&bytes)?;
    let hash = digest(&bytes);
    pins.insert(key, hash.clone());
    let updated = serde_json::to_vec_pretty(&pins)?;
    ensure!(updated.len() <= 1024 * 1024, "plugin lock file too large");
    publish(&cache.join(hash), &bytes)?;
    publish(&lock, &updated)?;
    Ok(bytes)
}

async fn download(client: &reqwest::Client, url: &str, expected: Option<&str>) -> Result<Vec<u8>> {
    let sidecar = fetch(client, &format!("{url}.sha256"), 4096).await?;
    let checksum =
        std::str::from_utf8(&sidecar)?.split_whitespace().next().context("empty checksum")?;
    ensure!(
        checksum.len() == 64 && checksum.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid release checksum"
    );
    ensure!(
        expected.is_none_or(|pin| pin.eq_ignore_ascii_case(checksum)),
        "pinned checksum mismatch"
    );
    let bytes = fetch(client, url, MAX_ASSET).await?;
    ensure!(checksum.eq_ignore_ascii_case(&digest(&bytes)), "release checksum mismatch");
    Ok(bytes)
}

async fn fetch(client: &reqwest::Client, url: &str, limit: usize) -> Result<Vec<u8>> {
    let mut response = client
        .get(url)
        .send()
        .await
        .and_then(reqwest::Response::error_for_status)
        .map_err(reqwest::Error::without_url)?;
    ensure!(response.status().is_success(), "unexpected release response");
    ensure!(response.content_length().is_none_or(|n| n <= limit as u64), "release asset too large");
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(reqwest::Error::without_url)? {
        ensure!(chunk.len() <= limit - bytes.len(), "release asset too large");
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn check_target(bytes: &[u8]) -> Result<()> {
    let arm = match ARCH {
        "aarch64" => true,
        "x86_64" => false,
        _ => bail!("unsupported plugin architecture"),
    };
    let valid = match OS {
        "linux" => {
            bytes.starts_with(b"\x7fELF\x02\x01")
                && bytes.get(16..20) == Some(&[3, 0, if arm { 183 } else { 62 }, 0])
        }
        "macos" => bytes.starts_with(&[0xcf, 0xfa, 0xed, 0xfe, if arm { 12 } else { 7 }, 0, 0, 1]),
        "windows" if bytes.starts_with(b"MZ") => {
            let offset =
                u32::from_le_bytes(bytes.get(60..64).context("short PE")?.try_into()?) as usize;
            let machine = if arm { [0x64, 0xaa] } else { [0x64, 0x86] };
            bytes.get(offset..offset + 6) == Some(&[b'P', b'E', 0, 0, machine[0], machine[1]])
        }
        _ => false,
    };
    ensure!(valid, "plugin must be built for {OS}-{ARCH}");
    Ok(())
}
