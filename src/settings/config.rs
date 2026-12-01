use serde::{Deserialize, Serialize};
use std::{
    path::PathBuf,
    sync::{LazyLock, Mutex},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub plugins_enabled: bool,
    pub plugin_enabled: std::collections::BTreeMap<String, bool>,
    pub plugin_versions: std::collections::BTreeMap<String, String>,
    pub plugin_settings:
        std::collections::BTreeMap<String, std::collections::BTreeMap<String, bool>>,
    pub plugin_logging: bool,
    pub access_override: bool,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            plugins_enabled: true,
            plugin_enabled: Default::default(),
            plugin_versions: Default::default(),
            plugin_settings: Default::default(),
            plugin_logging: true,
            access_override: true,
        }
    }
}
#[cfg(target_os = "android")]
pub fn app_dir() -> PathBuf {
    let package = std::fs::read("/proc/self/cmdline")
        .ok()
        .and_then(|bytes| {
            let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            std::str::from_utf8(&bytes[..end])
                .ok()
                .map(|s| s.split(':').next().unwrap_or(s).to_owned())
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "com.discord.workshop".to_owned());
    PathBuf::from("/data/data").join(package).join("files")
}

#[cfg(target_os = "windows")]
fn windows_app_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("USERPROFILE")
                .filter(|path| !path.is_empty())
                .map(|profile| PathBuf::from(profile).join("AppData").join("Local"))
        })
        .unwrap_or_else(std::env::temp_dir)
        .join("workshop-client")
}

#[cfg(not(any(target_os = "android", target_os = "windows")))]
fn xdg_dir(variable: &str, fallback: &str) -> PathBuf {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(fallback)
        })
        .join("workshop-client")
}

pub fn data_dir() -> PathBuf {
    #[cfg(target_os = "android")]
    {
        app_dir().join("workshop")
    }
    #[cfg(target_os = "windows")]
    {
        windows_app_dir()
    }
    #[cfg(not(any(target_os = "android", target_os = "windows")))]
    {
        xdg_dir("XDG_DATA_HOME", ".local/share")
    }
}

#[cfg(not(target_os = "android"))]
pub fn cache_dir() -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        windows_app_dir().join("cache")
    }
    #[cfg(not(target_os = "windows"))]
    {
        xdg_dir("XDG_CACHE_HOME", ".cache")
    }
}

fn path() -> PathBuf {
    #[cfg(any(target_os = "android", target_os = "windows"))]
    {
        data_dir().join("settings.json")
    }
    #[cfg(not(any(target_os = "android", target_os = "windows")))]
    {
        xdg_dir("XDG_CONFIG_HOME", ".config").join("settings.json")
    }
}
static CONFIG: LazyLock<Mutex<Config>> = LazyLock::new(|| {
    Mutex::new(
        std::fs::read(path())
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default(),
    )
});
pub fn get() -> Config {
    CONFIG.lock().unwrap_or_else(|e| e.into_inner()).clone()
}
pub fn set(index: u64, checked: bool) -> anyhow::Result<()> {
    let mut config = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = config.clone();
    match index {
        0 => next.plugins_enabled = checked,
        1 => next.plugin_logging = checked,
        2 => next.access_override = checked,
        index if index >= 1000 => {
            let setting = crate::plugins::events::schemas()
                .get((index - 1000) as usize)
                .ok_or_else(|| anyhow::anyhow!("unknown plugin setting"))?;
            next.plugin_settings
                .entry(setting.plugin_id.clone())
                .or_default()
                .insert(setting.key.clone(), checked);
        }
        index if index >= 100 => {
            let plugin = crate::plugins::catalog::list()
                .get((index - 100) as usize)
                .ok_or_else(|| anyhow::anyhow!("unknown plugin"))?;
            next.plugin_enabled.insert(plugin.id.clone(), checked);
        }
        _ => anyhow::bail!("unknown setting"),
    }
    save(&next)?;
    *config = next;
    Ok(())
}

#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn set_all_plugins(enabled: bool) -> anyhow::Result<()> {
    let mut config = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = config.clone();
    for plugin in crate::plugins::catalog::list() {
        next.plugin_enabled.insert(plugin.id.clone(), enabled);
    }
    save(&next)?;
    *config = next;
    Ok(())
}

#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn set_plugin_version(plugin_id: &str, version: &str) -> anyhow::Result<()> {
    let mut config = CONFIG.lock().unwrap_or_else(|e| e.into_inner());
    let mut next = config.clone();
    next.plugin_versions
        .insert(plugin_id.to_owned(), version.to_owned());
    save(&next)?;
    *config = next;
    Ok(())
}

fn save(next: &Config) -> anyhow::Result<()> {
    let path = path();
    std::fs::create_dir_all(path.parent().unwrap())?;
    let temporary = path.with_extension(format!("{}.tmp", std::process::id()));
    std::fs::write(&temporary, serde_json::to_vec_pretty(next)?)?;
    std::fs::rename(temporary, path)?;
    Ok(())
}
