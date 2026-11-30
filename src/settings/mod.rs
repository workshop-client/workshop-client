//! Native settings integration for desktop (GPUI) and Android (mobile UI-op bridge).
pub mod config;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod desktop;
#[cfg(target_os = "android")]
pub mod mobile;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) mod widgets;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use desktop::install;
