use crate::{Failure, HttpRequest, HttpResponse, Load, Manifest, Media, Track, abi::*};
use abi_stable::{
    prefix_type::PrefixTypeTrait,
    sabi_trait::prelude::TD_Opaque,
    std_types::{RResult, RString},
};
use async_ffi::FfiFuture;
use serde_json::Value;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    sync::Arc,
};

pub struct Host(Handle);
impl Host {
    pub async fn http(&self, request: HttpRequest) -> Result<HttpResponse, String> {
        call(&self.0, "http", request).await
    }
}

pub trait Plugin: Send + Sync + Sized + 'static {
    fn manifest(config: Value) -> Result<Manifest, String>;
    fn init(host: Host, config: Value) -> Result<Self, String>;
    fn load(
        &self,
        source: String,
        identifier: String,
    ) -> impl Future<Output = Result<Load, Failure>> + Send;
    fn open(
        &self,
        source: String,
        track: Track,
    ) -> impl Future<Output = Result<Media, Failure>> + Send;
    fn shutdown(&self) {}
}

struct Adapter<P>(Arc<P>);
impl<P: Plugin> Endpoint for Adapter<P> {
    fn request(&self, method: RString, body: RString) -> FfiFuture<Reply> {
        let plugin = self.0.clone();
        reply(async move {
            match method.as_str() {
                "load" => {
                    let (source, id) = decode(&body)?;
                    encode(plugin.load(source, id).await)
                }
                "open" => {
                    let (source, track) = decode(&body)?;
                    encode(plugin.open(source, track).await)
                }
                _ => Err("unsupported operation".into()),
            }
        })
    }
    fn shutdown(&self) {
        let _ = catch_unwind(AssertUnwindSafe(|| self.0.shutdown()));
    }
}

fn guarded<T>(f: impl FnOnce() -> Result<T, String>) -> RResult<T, RString> {
    catch_unwind(AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err("plugin panicked".into()))
        .map_err(RString::from)
        .into()
}

extern "C" fn manifest<P: Plugin>(config: RString) -> Reply {
    guarded(|| encode(P::manifest(decode(&config)?)?))
}
extern "C" fn init<P: Plugin>(host: Handle, config: RString) -> RResult<Handle, RString> {
    guarded(|| {
        let plugin = P::init(Host(host), decode(&config)?)?;
        Ok(Endpoint_TO::from_value(Adapter(Arc::new(plugin)), TD_Opaque))
    })
}

#[doc(hidden)]
pub fn root<P: Plugin>() -> PluginRootRef {
    PluginRoot { major: 3, minimum_minor: 0, manifest: manifest::<P>, init: init::<P> }
        .leak_into_prefix()
}

#[macro_export]
macro_rules! export_plugin {
    ($plugin:ty) => {
        #[$crate::export_root_module]
        pub fn kairo_plugin_root() -> $crate::PluginRootRef {
            $crate::root::<$plugin>()
        }
    };
}
