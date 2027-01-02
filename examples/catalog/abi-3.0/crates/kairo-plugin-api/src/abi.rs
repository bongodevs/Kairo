use abi_stable::{
    StableAbi,
    library::RootModule,
    sabi_trait,
    sabi_types::VersionStrings,
    std_types::{RBox, RResult, RString},
};
use async_ffi::{FfiFuture, FutureExt};
use futures_util::FutureExt as _;
use serde::{Serialize, de::DeserializeOwned};
use std::panic::AssertUnwindSafe;

pub type Reply = RResult<RString, RString>;

#[sabi_trait]
pub trait Endpoint: Send + Sync {
    fn request(&self, method: RString, body: RString) -> FfiFuture<Reply>;
    #[sabi(last_prefix_field)]
    fn shutdown(&self);
}

pub type Handle = Endpoint_TO<'static, RBox<()>>;

#[repr(C)]
#[derive(StableAbi)]
#[sabi(kind(Prefix(prefix_ref=PluginRootRef)))]
pub struct PluginRoot {
    pub major: u16,
    pub minimum_minor: u16,
    pub manifest: extern "C" fn(RString) -> Reply,
    #[sabi(last_prefix_field)]
    pub init: extern "C" fn(Handle, RString) -> RResult<Handle, RString>,
}

impl RootModule for PluginRootRef {
    abi_stable::declare_root_module_statics! {PluginRootRef}
    const BASE_NAME: &'static str = "kairo_plugin";
    const NAME: &'static str = "Kairo plugin";
    const VERSION_STRINGS: VersionStrings = VersionStrings::new("3.0.0");
}

pub fn encode(value: impl Serialize) -> Result<RString, String> {
    let body = serde_json::to_string(&value).map_err(|e| e.to_string())?;
    if body.len() > crate::MAX_MESSAGE {
        return Err("message too large".into());
    }
    Ok(body.into())
}

pub fn decode<T: DeserializeOwned>(s: &str) -> Result<T, String> {
    if s.len() > crate::MAX_MESSAGE {
        return Err("message too large".into());
    }
    serde_json::from_str(s).map_err(|e| e.to_string())
}

pub fn reply(
    f: impl Future<Output = Result<RString, String>> + Send + 'static,
) -> FfiFuture<Reply> {
    async move {
        match AssertUnwindSafe(f).catch_unwind().await {
            Ok(Ok(body)) => RResult::ROk(body),
            Ok(Err(e)) => RResult::RErr(e.into()),
            Err(_) => RResult::RErr("callback panicked".into()),
        }
    }
    .into_ffi()
}

pub async fn call<T: DeserializeOwned>(
    handle: &Handle,
    method: &str,
    input: impl Serialize,
) -> Result<T, String> {
    let body =
        handle.request(method.into(), encode(input)?).await.into_result().map_err(String::from)?;
    decode(body.as_str())
}
