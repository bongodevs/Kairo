use std::path::{Path, PathBuf};

use async_trait::async_trait;
use kairo_core::track::Track;
use songbird::input::{File as SongbirdFile, Input};

use crate::config::SourcesConfig;
use crate::source::{AudioSource, LoadOutcome, SourceContext};

pub(crate) struct LocalSource;

pub(crate) fn build(_: &SourcesConfig, _: &SourceContext) -> Option<Box<dyn AudioSource>> {
    Some(Box::new(LocalSource))
}

#[async_trait]
impl AudioSource for LocalSource {
    fn name(&self) -> &'static str {
        "local"
    }

    fn is_catch_all(&self) -> bool {
        true
    }

    fn can_handle(&self, identifier: &str) -> bool {
        let path = identifier.strip_prefix("file://").unwrap_or(identifier);
        Path::new(path).is_file()
    }

    async fn load(&self, identifier: &str, ctx: &SourceContext) -> LoadOutcome {
        let path = identifier.strip_prefix("file://").unwrap_or(identifier);
        ctx.probe_file(path, self.name()).await
    }

    async fn open(&self, track: &Track, _ctx: &SourceContext) -> Result<Input, String> {
        let info = track.info().ok_or_else(|| String::from("track is unresolved"))?;
        Ok(SongbirdFile::new(PathBuf::from(&info.identifier)).into())
    }
}
