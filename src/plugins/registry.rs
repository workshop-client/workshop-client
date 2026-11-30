//! Multi-version plugin catalog backed by the repository's `builds` branch `index.json`.
#![cfg_attr(target_os = "android", allow(dead_code))]
#[cfg(not(target_os = "android"))]
use anyhow::Context;
use anyhow::{Result, bail};
use serde::Deserialize;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{LazyLock, Mutex},
};

const INDEX_URL: &str =
    "https://raw.githubusercontent.com/workshop-client/workshop-client/builds/index.json";

#[derive(Clone, Debug, Deserialize)]
pub struct CatalogIndex {
    #[serde(default)]
    pub plugins: Vec<CatalogPlugin>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CatalogPlugin {
    pub id: String,
    #[serde(default)]
    pub versions: Vec<CatalogVersion>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct CatalogVersion {
    pub version: String,
    pub url: String,
    #[serde(default)]
    pub sha256: String,
    #[serde(default)]
    pub size: usize,
}

#[derive(Clone, Debug)]
pub enum CatalogState {
    Idle,
    Loading,
    Ready(CatalogIndex),
    Error,
}

struct Registry {
    state: CatalogState,
    status: Option<String>,
    active_bytes: HashMap<String, (String, Vec<u8>)>,
}

static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| {
    Mutex::new(Registry {
        state: CatalogState::Idle,
        status: None,
        active_bytes: HashMap::new(),
    })
});

pub fn state() -> CatalogState {
    REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .state
        .clone()
}

pub fn status() -> Option<String> {
    REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .status
        .clone()
}

pub fn ensure_loaded() {
    let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(reg.state, CatalogState::Idle) {
        reg.state = CatalogState::Loading;
        drop(reg);
        spawn_refresh();
    }
}

pub fn refresh() {
    {
        let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        reg.state = CatalogState::Loading;
        reg.status = Some("Refreshing plugin catalog...".into());
    }
    spawn_refresh();
}

fn spawn_refresh() {
    let _ = std::thread::Builder::new()
        .name("workshop-registry".into())
        .spawn(|| {
            let fetched = fetch_bytes(INDEX_URL).and_then(|bytes| {
                serde_json::from_slice::<CatalogIndex>(&bytes).map_err(Into::into)
            });
            let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
            match fetched {
                Ok(index) => {
                    reg.status = None;
                    reg.state = CatalogState::Ready(index);
                }
                Err(err) => {
                    reg.status = Some(format!("Catalog unavailable: {err}"));
                    reg.state = CatalogState::Error;
                }
            }
        });
}

pub fn versions_for(plugin_id: &str, bundled_version: &str) -> Vec<CatalogVersion> {
    let reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let mut versions = match &reg.state {
        CatalogState::Ready(index) => index
            .plugins
            .iter()
            .find(|p| p.id == plugin_id)
            .map(|p| p.versions.clone())
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    if !versions.iter().any(|v| v.version == bundled_version) {
        versions.push(CatalogVersion {
            version: bundled_version.to_owned(),
            url: String::new(),
            sha256: String::new(),
            size: 0,
        });
    }
    versions
}

pub fn active_version(plugin_id: &str, bundled_version: &str) -> String {
    if let Some((ver, _)) = REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .active_bytes
        .get(plugin_id)
    {
        return ver.clone();
    }
    crate::settings::config::get()
        .plugin_versions
        .get(plugin_id)
        .cloned()
        .unwrap_or_else(|| bundled_version.to_owned())
}

pub fn active_bytes(plugin_id: &str, bundled_version: &str, bundled_bytes: &[u8]) -> Vec<u8> {
    if let Some((_, bytes)) = REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .active_bytes
        .get(plugin_id)
    {
        return bytes.clone();
    }
    let selected = crate::settings::config::get()
        .plugin_versions
        .get(plugin_id)
        .cloned();
    if let Some(version) = selected
        && version != bundled_version
        && let Ok(bytes) = std::fs::read(cached_wasm_path(plugin_id, &version))
        && bytes.starts_with(b"\0asm")
    {
        REGISTRY
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_bytes
            .insert(plugin_id.to_owned(), (version, bytes.clone()));
        return bytes;
    }
    bundled_bytes.to_vec()
}

pub fn switch_version(plugin_id: &str, bundled_version: &str, target: CatalogVersion) {
    let plugin_id = plugin_id.to_owned();
    let bundled_version = bundled_version.to_owned();
    if target.version == bundled_version && target.url.is_empty() {
        let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        reg.active_bytes.remove(&plugin_id);
        reg.status = Some(format!(
            "Switched {plugin_id} to bundled v{bundled_version}"
        ));
        drop(reg);
        let _ = crate::settings::config::set_plugin_version(&plugin_id, &bundled_version);
        crate::plugins::events::reload(&plugin_id);
        return;
    }

    {
        let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
        reg.status = Some(format!("Downloading {plugin_id} v{}...", target.version));
    }

    let _ = std::thread::Builder::new()
        .name("workshop-plugin-install".into())
        .spawn(move || {
            let result = install_version(&plugin_id, &target);
            let mut reg = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
            match result {
                Ok(bytes) => {
                    reg.active_bytes
                        .insert(plugin_id.clone(), (target.version.clone(), bytes));
                    reg.status = Some(format!("Active: {plugin_id} v{}", target.version));
                    drop(reg);
                    let _ =
                        crate::settings::config::set_plugin_version(&plugin_id, &target.version);
                    crate::plugins::events::reload(&plugin_id);
                }
                Err(err) => {
                    reg.status = Some(format!("Version switch failed: {err}"));
                }
            }
        });
}

fn install_version(plugin_id: &str, target: &CatalogVersion) -> Result<Vec<u8>> {
    let path = cached_wasm_path(plugin_id, &target.version);
    if let Ok(existing) = std::fs::read(&path)
        && verify_wasm(&existing, &target.sha256)
    {
        return Ok(existing);
    }
    if !target.url.starts_with("https://") {
        bail!("invalid download URL");
    }
    let bytes = fetch_bytes(&target.url)?;
    if !verify_wasm(&bytes, &target.sha256) {
        bail!("downloaded plugin failed WASM/SHA-256 verification");
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, &bytes)?;
    Ok(bytes)
}

fn verify_wasm(bytes: &[u8], expected_sha256: &str) -> bool {
    if bytes.len() < 8 || bytes.len() > 4 * 1024 * 1024 || !bytes.starts_with(b"\0asm") {
        return false;
    }
    if expected_sha256.is_empty() {
        return true;
    }
    sha256_hex(bytes).eq_ignore_ascii_case(expected_sha256)
}

fn cached_wasm_path(plugin_id: &str, version: &str) -> PathBuf {
    crate::settings::config::data_dir()
        .join("versions")
        .join(plugin_id)
        .join(version)
        .join("plugin.wasm")
}

#[cfg(not(target_os = "android"))]
fn fetch_bytes(url: &str) -> Result<Vec<u8>> {
    let output = std::process::Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--max-time",
            "20",
            "--max-filesize",
            "4194304",
            "--",
            url,
        ])
        .output()
        .context("curl unavailable")?;
    if !output.status.success() {
        bail!(
            "{}",
            String::from_utf8_lossy(&output.stderr).trim().to_owned()
        );
    }
    Ok(output.stdout)
}

#[cfg(target_os = "android")]
fn fetch_bytes(url: &str) -> Result<Vec<u8>> {
    let (status, body) = crate::phoenix::bridge::http_get(url)?;
    if !(200..300).contains(&status) {
        bail!("HTTP {status}");
    }
    Ok(body.into_bytes())
}

/// Pure-Rust SHA-256 hex digest for verifying downloaded `.wasm` artifacts.
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut msg = data.to_vec();
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
}
