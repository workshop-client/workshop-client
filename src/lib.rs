//! Workshop WASM host and native Phoenix integration.

mod commands;
#[cfg(any(
    all(target_os = "linux", target_arch = "x86_64"),
    target_os = "android"
))]
mod phoenix;
mod plugins;
mod profiles;
mod settings;

pub use plugins::diagnostics::{dispatch_plugin_event, prepare_plugin_image};
pub use plugins::wasm::{run_plugin, transform_message, transform_text};
pub use workshop_sdk::MessageEvent;
