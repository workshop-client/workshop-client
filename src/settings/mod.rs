//! Native settings integration. New page IDs are intercepted before native dispatch.
pub mod config;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod desktop;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod widgets;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub use desktop::install;
