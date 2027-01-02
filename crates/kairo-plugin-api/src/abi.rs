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
use std::{io, panic::AssertUnwindSafe};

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

struct Message(Vec<u8>);

impl io::Write for Message {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > crate::MAX_MESSAGE - self.0.len() {
            return Err(io::Error::other("message too large"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub fn encode(value: impl Serialize) -> Result<RString, String> {
    let mut body = Message(Vec::new());
    serde_json::to_writer(&mut body, &value).map_err(|e| e.to_string())?;
    String::from_utf8(body.0).map(RString::from).map_err(|e| e.to_string())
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

#[test]
fn bounds_encoded_json_including_escapes() {
    assert!(encode("\n".repeat(crate::MAX_MESSAGE / 2)).is_err());
    assert!(encode("x".repeat(crate::MAX_MESSAGE - 2)).is_ok());
}
