#![deny(unsafe_code)]

// The generated stable vtables and exported root require FFI glue.
#[allow(unsafe_code, non_local_definitions)]
mod abi;
#[cfg(feature = "host")]
pub mod host;
mod model;
#[cfg(feature = "sdk")]
mod sdk;

#[doc(hidden)]
pub use abi::PluginRootRef;
#[doc(hidden)]
pub use abi_stable::export_root_module;
pub use model::*;
#[cfg(feature = "sdk")]
pub use sdk::{Host, Plugin, root};
