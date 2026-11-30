//! Plugin profile tabs and platform renderers.

#[cfg(target_os = "android")]
pub(crate) mod android;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod desktop;
pub(crate) mod tabs;
