//! Phoenix loading and native event adapters.

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod access;
#[cfg(target_os = "android")]
pub(crate) mod bridge;
pub(crate) mod loader;
#[cfg(any(all(target_os = "linux", target_arch = "x86_64"), target_os = "android"))]
pub(crate) mod messages;
#[cfg(any(all(target_os = "linux", target_arch = "x86_64"), target_os = "android"))]
pub(crate) mod transport;
