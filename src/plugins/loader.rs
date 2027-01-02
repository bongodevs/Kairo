use super::{
    codec::PluginCodec,
    install::{self, Candidate},
    runtime::{Host, Runtime},
    source::{Adapter, matches_host},
};
use crate::{
    config::{Config, Plugin, valid_name},
    utils::locked,
};
use anyhow::{Context, Result, ensure};
use kairo_core::track::codec::TrackCodecs;
use kairo_plugin_api::{Manifest, Source, host::Library};
use kairo_sources::{
    SourceRegistry,
    migrated::{self, JIOSAAVN},
};
use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default)]
pub(crate) struct Plugins {
    pub versions: Vec<(String, String)>,
    active: Vec<Arc<Runtime>>,
    markers: Mutex<Vec<PathBuf>>,
}

impl Plugins {
    pub async fn start(
        config: &Config,
        sources: SourceRegistry,
    ) -> Result<(Self, SourceRegistry, TrackCodecs)> {
        if !config.plugin.iter().any(|p| p.enabled)
            && (!config.plugins.auto_scan
                || !tokio::fs::try_exists(&config.plugins.directory).await?)
        {
            return Ok((Self::default(), sources, TrackCodecs::new()));
        }
        let config = config.clone();
        tokio::task::spawn_blocking(move || Self::load(&config, sources)).await?
    }

    fn load(
        config: &Config,
        mut sources: SourceRegistry,
    ) -> Result<(Self, SourceRegistry, TrackCodecs)> {
        let mut plugins = Self::default();
        let mut codecs = TrackCodecs::new();
        let mut claims = Vec::new();
        for candidate in install::discover(config)? {
            let name = &candidate.entry.name;
            let result =
                plugins.activate(config, &candidate, &mut sources, &mut codecs, &mut claims);
            if let Err(error) = result {
                tracing::warn!(plugin = %name, %error, "plugin skipped");
            }
        }
        Ok((plugins, sources, codecs))
    }

    fn activate(
        &mut self,
        config: &Config,
        candidate: &Candidate,
        sources: &mut SourceRegistry,
        codecs: &mut TrackCodecs,
        claims: &mut Vec<Source>,
    ) -> Result<()> {
        let entry = &candidate.entry;
        let staged = install::stage(&config.plugins.directory, candidate)?;
        let mut guard = Marker(Some(staged.marker.clone()));
        let settings = serde_json::to_value(&entry.config)?;
        let mut lib = Library::load(&staged.path, &settings)?;
        validate(entry, &lib.manifest, sources, claims)?;
        if entry.replacements().any(|name| name == JIOSAAVN) {
            tracing::warn!("JioSaavn is now plugin-only. Remove source:jiosaavn from replaces.");
        }
        let version = lib.manifest.version.clone();
        let registrations = std::mem::take(&mut lib.manifest.sources);
        let host = Host {
            client: entry.grants("http").then(|| match registrations.as_slice() {
                [source] if source.name == JIOSAAVN => sources.jiosaavn_client().clone(),
                _ => sources.media_client().clone(),
            }),
            timeout: Duration::from_millis(config.plugins.http_timeout_ms),
        };
        let runtime = Arc::new(Runtime::new(lib.init(host)?));
        for source in registrations {
            let original = sources.active_builtin(&source.name);
            if original.is_none() && source.name != JIOSAAVN {
                codecs.register(PluginCodec::new(&source.name))?;
            }
            sources.register(Box::new(Adapter {
                source: source.clone(),
                runtime: runtime.clone(),
                original,
            }));
            claims.push(source);
        }
        self.versions.push((entry.name.clone(), version));
        self.active.push(runtime);
        locked(&self.markers).push(staged.marker);
        guard.0 = None;
        tracing::info!(plugin = %entry.name, "plugin loaded");
        Ok(())
    }

    pub async fn disarm(&self) {
        // A later process may have armed the same build by the time we shut down.
        let markers = std::mem::take(&mut *locked(&self.markers));
        for marker in markers {
            if let Err(e) = tokio::fs::remove_file(marker).await
                && e.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(error = %e, "could not clear plugin startup marker");
            }
        }
    }

    pub async fn stop(&self) {
        for runtime in &self.active {
            runtime.stop().await;
        }
        self.disarm().await;
    }
}

struct Marker(Option<PathBuf>);
impl Drop for Marker {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

pub(super) fn validate(
    entry: &Plugin,
    manifest: &Manifest,
    registry: &SourceRegistry,
    claims: &[Source],
) -> Result<()> {
    ensure!(entry.name == manifest.name, "manifest name mismatch");
    semver::Version::parse(&manifest.version).context("invalid plugin version")?;
    ensure!(!manifest.sources.is_empty() && entry.grants("sources"), "source capability required");
    ensure!(manifest.requires.iter().all(|c| entry.grants(c)), "required capability denied");
    for target in entry.replacements() {
        ensure!(
            target == JIOSAAVN || registry.active_builtin(target).is_some(),
            "inactive replacement target {target}"
        );
        ensure!(
            manifest.sources.iter().any(|s| s.name == target),
            "manifest missing replacement {target}"
        );
    }
    for (i, source) in manifest.sources.iter().enumerate() {
        if source.name == JIOSAAVN {
            ensure!(
                entry.name == "sources" && entry.config.contains_key(JIOSAAVN),
                "JioSaavn requires an explicit sources plugin with [plugin.config.jiosaavn]"
            );
            ensure!(registry.jiosaavn_enabled(), "JioSaavn is disabled by the host");
            ensure!(
                source.hosts == [migrated::HOST]
                    && source.prefixes.len() == migrated::PREFIXES.len()
                    && migrated::PREFIXES
                        .iter()
                        .all(|p| source.prefixes.iter().any(|claim| claim == p)),
                "incompatible JioSaavn claims"
            );
        } else {
            ensure!(
                valid_name(&source.name)
                    && (!registry.is_reserved(&source.name)
                        || entry.replacements().any(|s| s == source.name)),
                "invalid or reserved source {}",
                source.name
            );
            ensure!(
                !source.prefixes.iter().any(|p| migrated::PREFIXES.contains(&p.as_str()))
                    && !source.hosts.iter().any(|h| matches_host(migrated::HOST, h)),
                "reserved JioSaavn claim"
            );
        }
        ensure!(!source.prefixes.is_empty() || !source.hosts.is_empty(), "missing source claims");
        for prefix in &source.prefixes {
            ensure!(
                prefix.strip_suffix(':').is_some_and(valid_name)
                    && !matches!(prefix.as_str(), "http:" | "https:"),
                "invalid prefix {prefix}"
            );
        }
        for host in &source.hosts {
            ensure!(
                host.split('.').all(|label| valid_name(label)
                    && !label.starts_with('-')
                    && !label.ends_with('-')),
                "invalid host {host}"
            );
        }
        for other in claims.iter().chain(&manifest.sources[..i]) {
            ensure!(source.name != other.name, "duplicate source {}", source.name);
            ensure!(
                !source.prefixes.iter().any(|p| other.prefixes.contains(p)),
                "duplicate source prefix"
            );
            ensure!(
                !source
                    .hosts
                    .iter()
                    .any(|a| other.hosts.iter().any(|b| matches_host(a, b) || matches_host(b, a))),
                "overlapping source hosts"
            );
        }
    }
    Ok(())
}
