use crate::{Failure, HttpRequest, HttpResponse, Load, Manifest, Media, Track, abi::*};
use abi_stable::{
    library::lib_header_from_path, sabi_trait::prelude::TD_Opaque, std_types::RString,
};
use async_ffi::FfiFuture;
use serde_json::Value;
use std::{path::Path, sync::Arc};

pub trait Http: Send + Sync + 'static {
    fn send(
        &self,
        request: HttpRequest,
    ) -> impl Future<Output = Result<HttpResponse, String>> + Send;
}

struct Callbacks<H>(Arc<H>);
impl<H: Http> Endpoint for Callbacks<H> {
    fn request(&self, method: RString, body: RString) -> FfiFuture<Reply> {
        let host = self.0.clone();
        reply(async move {
            if method != "http" {
                return Err("unsupported host operation".into());
            }
            encode(host.send(decode(&body)?).await?)
        })
    }
    fn shutdown(&self) {}
}

pub struct Library {
    root: PluginRootRef,
    config: RString,
    pub manifest: Manifest,
}

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum LoadError {
    #[error("invalid native library: {0}")]
    Library(String),
    #[error("unsupported plugin ABI {0}.{1}")]
    Version(u16, u16),
    #[error("invalid plugin config or manifest")]
    Manifest,
    #[error("plugin initialization failed")]
    Init,
}

fn compatible(major: u16, minimum_minor: u16, host_minor: u16) -> Result<(), LoadError> {
    if major != 3 || minimum_minor > host_minor {
        return Err(LoadError::Version(major, minimum_minor));
    }
    Ok(())
}

impl Library {
    pub fn load(path: &Path, config: &Value) -> Result<Self, LoadError> {
        let header = lib_header_from_path(path).map_err(|e| LoadError::Library(e.to_string()))?;
        let root = header
            .init_root_module::<PluginRootRef>()
            .map_err(|e| LoadError::Library(e.to_string()))?;
        compatible(root.major(), root.minimum_minor(), 0)?;
        let config = encode(config).map_err(|_| LoadError::Manifest)?;
        let body =
            (root.manifest())(config.clone()).into_result().map_err(|_| LoadError::Manifest)?;
        Ok(Self { root, config, manifest: decode(&body).map_err(|_| LoadError::Manifest)? })
    }
    pub fn init(self, host: impl Http) -> Result<Instance, LoadError> {
        let callbacks = Endpoint_TO::from_value(Callbacks(Arc::new(host)), TD_Opaque);
        (self.root.init())(callbacks, self.config)
            .into_result()
            .map(Instance)
            .map_err(|_| LoadError::Init)
    }
}

pub struct Instance(Handle);
impl Instance {
    pub async fn load(&self, source: &str, id: &str) -> Result<Load, Failure> {
        call(&self.0, "load", (source, id)).await.map_err(Failure::Unavailable)?
    }
    pub async fn open(&self, source: &str, track: Track) -> Result<Media, Failure> {
        call(&self.0, "open", (source, track)).await.map_err(Failure::Unavailable)?
    }
}
impl Drop for Instance {
    fn drop(&mut self) {
        self.0.shutdown()
    }
}

#[test]
fn checks_both_abi_numbers() {
    assert!(compatible(3, 0, 0).is_ok());
    assert!(compatible(3, 0, 1).is_ok());
    assert!(compatible(2, 0, 0).is_err());
    assert!(compatible(3, 1, 0).is_err());
}
