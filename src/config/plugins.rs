use serde::Deserialize;
use std::{collections::HashSet, fmt, path::PathBuf};

#[derive(Clone, Debug, Deserialize)]
#[serde(default, deny_unknown_fields, rename_all = "camelCase")]
pub struct Plugins {
    pub directory: PathBuf,
    pub auto_scan: bool,
    pub http_timeout_ms: u64,
}

impl Default for Plugins {
    fn default() -> Self {
        Self { directory: "plugins".into(), auto_scan: true, http_timeout_ms: 5000 }
    }
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Plugin {
    pub name: String,
    #[serde(default = "enabled")]
    pub enabled: bool,
    pub repo: Option<String>,
    pub tag: Option<String>,
    pub path: Option<PathBuf>,
    pub capabilities: Option<Vec<String>>,
    #[serde(default)]
    pub config: toml::Table,
}

fn enabled() -> bool {
    true
}

impl fmt::Debug for Plugin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Plugin")
            .field("name", &self.name)
            .field("enabled", &self.enabled)
            .finish_non_exhaustive()
    }
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn component(value: &str) -> bool {
    !matches!(value, "" | "." | "..")
        && value.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

impl Plugin {
    pub(crate) fn grants(&self, cap: &str) -> bool {
        self.capabilities
            .as_ref()
            .map_or(matches!(cap, "sources" | "http"), |caps| caps.iter().any(|c| c == cap))
    }
}

impl Plugins {
    pub(crate) fn validate(&self, entries: &[Plugin]) -> Result<(), String> {
        if self.directory.as_os_str().is_empty() || self.http_timeout_ms == 0 {
            return Err("plugins require a directory and a positive HTTP timeout".into());
        }
        let mut names = HashSet::new();
        for entry in entries {
            let name = &entry.name;
            if !valid_name(name) || !names.insert(name) {
                return Err(format!("invalid or duplicate plugin name: {name}"));
            }
            match (&entry.repo, &entry.tag, &entry.path) {
                (Some(repo), Some(tag), None)
                    if repo
                        .split_once('/')
                        .is_some_and(|(owner, project)| component(owner) && component(project))
                        && component(tag) => {}
                (None, None, None) => {}
                (None, None, Some(path)) if !path.as_os_str().is_empty() => {}
                _ => {
                    return Err(format!(
                        "plugin {name}: expected repo and tag, local path or neither"
                    ));
                }
            }
            if entry
                .capabilities
                .iter()
                .flatten()
                .any(|cap| !matches!(cap.as_str(), "sources" | "http"))
            {
                return Err(format!("plugin {name}: unsupported capability"));
            }
        }
        Ok(())
    }
}

#[test]
fn minimal_and_invalid_entries() {
    use super::Config;
    let cfg: Config = toml::from_str("[[plugin]]\nname='demo'").unwrap();
    let entry = &cfg.plugin[0];
    assert!(entry.enabled && entry.grants("sources") && entry.grants("http"));
    assert_eq!(cfg.plugins.directory, PathBuf::from("plugins"));
    assert!(cfg.plugins.auto_scan);
    assert_eq!(cfg.plugins.http_timeout_ms, 5000);
    assert!(toml::from_str::<Config>("[[plugin]]\nname='demo'\nreplaces=[]").is_err());
    for bad in
        ["repo='a/b'", "capabilities=['filters']", "tag='v1'", "path='x'\nrepo='a/b'\ntag='v1'"]
    {
        let cfg: Config = toml::from_str(&format!("[[plugin]]\nname='demo'\n{bad}")).unwrap();
        assert!(cfg.validate().is_err());
    }
}
