use semver::Version;
use serde::Deserialize;

use crate::config::{LogFormat, LoggingConfig};
use crate::telemetry::ansi::{ACCENT, BOLD, DIM, RESET};

const RELEASES_API: &str = "https://api.github.com/repos/bongodevs/Kairo/releases/latest";
const IMAGE: &str = "ghcr.io/bongodevs/kairo:latest";

#[derive(Deserialize)]
struct Release {
    tag_name: String,
}

pub async fn check(logging: &LoggingConfig, mut shutdown: tokio::sync::watch::Receiver<bool>) {
    if std::env::var_os("KAIRO_NO_UPDATE_CHECK").is_some() || *shutdown.borrow() {
        return;
    }

    let Ok(current) = Version::parse(env!("CARGO_PKG_VERSION")) else {
        return;
    };

    tokio::select! {
        _ = shutdown.wait_for(|&seen| seen) => {}
        release = latest() => {
            if let Ok(Some(release)) = release
                && let Some(latest) = upgrade_to(&current, &release.tag_name)
            {
                announce(logging, &current, &latest);
            }
        }
    }
}

fn announce(logging: &LoggingConfig, current: &Version, latest: &Version) {
    if logging.format == LogFormat::Json {
        tracing::warn!(%current, %latest, "a new Kairo release is available");
        return;
    }

    let (accent, bold, dim, reset) =
        if logging.color { (ACCENT, BOLD, DIM, RESET) } else { ("", "", "", "") };

    println!(
        "\n  {accent}▍{reset} {bold}Kairo v{latest} is available{reset}  {dim}· running v{current}{reset}\
         \n  {accent}▍{reset} {dim}docker pull {IMAGE}  ·  then restart the container{reset}\n"
    );
}

fn upgrade_to(current: &Version, tag: &str) -> Option<Version> {
    Version::parse(tag.trim_start_matches('v')).ok().filter(|latest| latest > current)
}

async fn latest() -> reqwest::Result<Option<Release>> {
    let client = reqwest::Client::builder()
        .user_agent(kairo_core::http::USER_AGENT)
        .timeout(kairo_core::http::REQUEST_TIMEOUT)
        .build()?;

    let response =
        client.get(RELEASES_API).header("Accept", "application/vnd.github+json").send().await?;

    if !response.status().is_success() {
        return Ok(None);
    }

    Ok(Some(response.json::<Release>().await?))
}
