#![forbid(unsafe_code)]

use kairo_plugin_api::{Failure, Host, Load, Manifest, Media, Playback, Plugin, Source, Track};
use serde_json::Value;

struct Catalog {
    url: String,
}

impl Plugin for Catalog {
    fn manifest(config: Value) -> Result<Manifest, String> {
        let playback = if config["mirror"] == true {
            Playback::Mirror {
                providers: vec![],
                direct_fallback: config["directFallback"] == true,
            }
        } else {
            Playback::Direct
        };
        Ok(Manifest {
            name: "catalog".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            requires: vec![],
            sources: vec![Source {
                name: "catalog".into(),
                prefixes: vec!["catalog:".into()],
                hosts: vec![],
                playback,
            }],
        })
    }
    fn init(_: Host, config: Value) -> Result<Self, String> {
        Ok(Self { url: config["url"].as_str().unwrap_or("https://example.org/audio.opus").into() })
    }
    async fn load(&self, _: String, id: String) -> Result<Load, Failure> {
        let mut track = Track {
            identifier: id.clone(),
            title: "Example".into(),
            author: "Catalog".into(),
            length: Some(120000),
            is_seekable: true,
            data: Some("v1".into()),
            ..Track::default()
        };
        if id == "catalog:preview" {
            track.plugin_info.insert("isPreview".into(), true.into());
            track
                .plugin_info
                .insert("previewUrl".into(), "https://example.org/preview.opus".into());
        }
        Ok(Load::Track(track))
    }
    async fn open(&self, _: String, track: Track) -> Result<Media, Failure> {
        if track.data.as_deref() != Some("v1") {
            return Err(Failure::Rejected("missing payload".into()));
        }
        Ok(Media { url: self.url.clone(), headers: Default::default() })
    }
}

kairo_plugin_api::export_plugin!(Catalog);
