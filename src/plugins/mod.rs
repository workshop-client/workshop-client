//! Plugin catalog, WebAssembly execution, and host services.

pub(crate) mod assets;
pub(crate) mod catalog;
pub(crate) mod context;
pub(crate) mod diagnostics;
pub(crate) mod events;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod images;
pub(crate) mod network;
pub(crate) mod registry;
pub(crate) mod wasm;
