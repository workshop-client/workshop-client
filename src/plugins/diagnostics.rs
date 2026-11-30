//! Plugin diagnostics used by the developer CLI.
use super::{assets, catalog, events};
use anyhow::{Context, Result};

/// Developer entry point for inspecting a plugin's generic event responses.
pub fn dispatch_plugin_event(id: &str, event: serde_json::Value) -> Result<serde_json::Value> {
    assets::start()?;
    let plugin = catalog::list()
        .iter()
        .find(|plugin| plugin.id == id)
        .context("unknown plugin")?;
    if let serde_json::Value::Array(events) = event {
        let results = events
            .into_iter()
            .map(|event| events::dispatch(plugin, event))
            .collect::<Result<Vec<_>>>()?;
        Ok(results.into())
    } else {
        events::dispatch(plugin, event)
    }
}

/// Resolve and materialize one plugin image for native-adapter diagnostics.
pub fn prepare_plugin_image(id: &str, url: &str, path: &std::path::Path) -> Result<()> {
    let replacement = dispatch_plugin_event(id, serde_json::json!({"type":"image","url":url}))?;
    let url = replacement
        .as_str()
        .context("plugin did not rewrite image")?;
    if !assets::owns(url) {
        anyhow::bail!("diagnostic expects a prepared local image");
    }
    let output = std::process::Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--noproxy",
            "*",
            "--max-time",
            "30",
            "--",
            url,
        ])
        .output()?;
    if !output.status.success() {
        anyhow::bail!("prepared image request failed");
    }
    std::fs::write(path, output.stdout)?;
    Ok(())
}
