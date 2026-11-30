//! Nonblocking, bounded HTTP jobs for plugin background callbacks and commands.
#[cfg(not(target_os = "android"))]
use anyhow::Context;
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex},
};
type Job = Arc<Mutex<Option<Value>>>;
static JOBS: LazyLock<Mutex<HashMap<(String, String), Job>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn get(plugin: &str, url: &str) -> Result<Value> {
    let key = (plugin.to_owned(), url.to_owned());
    let mut jobs = JOBS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(job) = jobs.get(&key) {
        let ready = job.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(response) = ready {
            jobs.remove(&key);
            return Ok(response);
        }
        return Ok(json!({"pending":true}));
    }
    if jobs.keys().filter(|(id, _)| id == plugin).count() >= 8 {
        bail!("too many pending plugin HTTP requests");
    }
    let job = Arc::new(Mutex::new(None));
    jobs.insert(key.clone(), job.clone());
    let url = url.to_owned();
    if let Err(error) = std::thread::Builder::new()
        .name("workshop-plugin-http".into())
        .spawn(move || {
            let response = fetch(&url).unwrap_or_else(|_| json!({"status":0,"body":""}));
            *job.lock().unwrap_or_else(|e| e.into_inner()) = Some(response);
        })
    {
        jobs.remove(&key);
        return Err(error.into());
    }
    Ok(json!({"pending":true}))
}

/// Synchronous bounded binary HTTPS GET for background slash-command execution.
pub fn get_bytes(url: &str) -> Result<Value> {
    let (status, bytes) = fetch_bytes(url)?;
    if bytes.len() > 4 * 1024 * 1024 {
        bail!("binary HTTP response too large");
    }
    Ok(json!({
        "status": status,
        "data_base64": base64_encode(&bytes),
    }))
}

/// Synchronous capability-scoped HTTPS request (`GET`/`POST`/`PUT`/`PATCH`/`DELETE`)
/// for background plugin workers (profile tabs, commands, auth exchange).
pub fn request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&str>,
) -> Result<Value> {
    if !matches!(method, "GET" | "POST" | "PUT" | "PATCH" | "DELETE") {
        bail!("unsupported HTTP method");
    }
    if let Some(body) = body
        && body.len() > 64 * 1024
    {
        bail!("HTTP request body too large");
    }
    let (status, raw) = send_request(method, url, headers, body.map(str::as_bytes))?;
    if raw.len() > 4 * 1024 * 1024 {
        bail!("HTTP response too large");
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    Ok(json!({
        "status": status,
        "body": text,
    }))
}

#[cfg(target_os = "android")]
fn fetch(url: &str) -> Result<Value> {
    match crate::phoenix::bridge::http_get(url) {
        Ok((status, body)) => Ok(json!({"status": status, "body": body})),
        Err(error) => {
            crate::phoenix::loader::log_error(&format!("http_get failed for {url}: {error:#}"));
            Err(error)
        }
    }
}

#[cfg(target_os = "android")]
fn fetch_bytes(url: &str) -> Result<(u16, Vec<u8>)> {
    match crate::phoenix::bridge::http_get_bytes(url) {
        Ok(res) => Ok(res),
        Err(error) => {
            crate::phoenix::loader::log_error(&format!("http_get_bytes failed for {url}: {error:#}"));
            Err(error)
        }
    }
}

#[cfg(target_os = "android")]
fn send_request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
) -> Result<(u16, Vec<u8>)> {
    match crate::phoenix::bridge::http_request(method, url, headers, body) {
        Ok(res) => Ok(res),
        Err(error) => {
            crate::phoenix::loader::log_error(&format!("http_request {method} {url} failed: {error:#}"));
            Err(error)
        }
    }
}

#[cfg(not(target_os = "android"))]
fn fetch(url: &str) -> Result<Value> {
    let (status, raw) = fetch_bytes(url)?;
    let body = String::from_utf8(raw)?;
    Ok(json!({"status": status, "body": body}))
}

#[cfg(not(target_os = "android"))]
fn fetch_bytes(url: &str) -> Result<(u16, Vec<u8>)> {
    let output = std::process::Command::new("curl")
        .args([
            "--silent",
            "--show-error",
            "--location",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            "20",
            "--max-filesize",
            "8388608",
            "--write-out",
            "\n%{http_code}",
            "--",
            url,
        ])
        .output()?;
    if !output.status.success() || output.stdout.len() > 8 * 1024 * 1024 + 16 {
        bail!("plugin HTTP request failed");
    }
    let split = output
        .stdout
        .iter()
        .rposition(|&b| b == b'\n')
        .context("HTTP status missing")?;
    let status_str = std::str::from_utf8(&output.stdout[split + 1..])?;
    let status = status_str.trim().parse::<u16>()?;
    let mut body = output.stdout;
    body.truncate(split);
    Ok((status, body))
}

#[cfg(not(target_os = "android"))]
fn send_request(
    method: &str,
    url: &str,
    headers: &[(String, String)],
    body: Option<&[u8]>,
) -> Result<(u16, Vec<u8>)> {
    use std::io::Write;
    use std::process::Stdio;

    // Pass sensitive headers (like Authorization) via a temporary curl config
    // file (0600) or stdin, never on the command line where `ps` could read them.
    let mut cmd = std::process::Command::new("curl");
    cmd.args([
        "--silent",
        "--show-error",
        "--location",
        "--proto",
        "=https",
        "--proto-redir",
        "=https",
        "--max-time",
        "20",
        "--max-filesize",
        "4194304",
        "--request",
        method,
        "--write-out",
        "\n%{http_code}",
    ]);

    let mut tmp_cfg: Option<std::path::PathBuf> = None;
    if !headers.is_empty() {
        let mut cfg = String::new();
        for (k, v) in headers {
            if k.contains(['\r', '\n', '"']) || v.contains(['\r', '\n', '"']) {
                continue;
            }
            cfg.push_str("header = \"");
            cfg.push_str(k);
            cfg.push_str(": ");
            cfg.push_str(v);
            cfg.push_str("\"\n");
        }
        let dir = crate::settings::config::data_dir().join("cache");
        let _ = std::fs::create_dir_all(&dir);
        static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let path = dir.join(format!(
            "req-{}-{}.cfg",
            std::process::id(),
            SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .mode(0o600)
                .open(&path)?;
            file.write_all(cfg.as_bytes())?;
        }
        #[cfg(not(unix))]
        std::fs::write(&path, cfg.as_bytes())?;
        cmd.arg("--config").arg(&path);
        tmp_cfg = Some(path);
    }

    if body.is_some() {
        cmd.args(["--data-binary", "@-"]);
        cmd.stdin(Stdio::piped());
    } else {
        cmd.stdin(Stdio::null());
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.arg("--").arg(url);

    let mut child = cmd.spawn()?;
    if let Some(payload) = body
        && let Some(mut stdin) = child.stdin.take()
    {
        let _ = stdin.write_all(payload);
    }
    let output = child.wait_with_output()?;
    if let Some(path) = tmp_cfg {
        let _ = std::fs::remove_file(path);
    }
    if !output.status.success() || output.stdout.len() > 4 * 1024 * 1024 + 16 {
        bail!("plugin HTTP request failed");
    }
    let split = output
        .stdout
        .iter()
        .rposition(|&b| b == b'\n')
        .context("HTTP status missing")?;
    let status_str = std::str::from_utf8(&output.stdout[split + 1..])?;
    let status = status_str.trim().parse::<u16>()?;
    let mut out = output.stdout;
    out.truncate(split);
    Ok((status, out))
}

pub fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(TABLE[((n >> 6) & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(TABLE[(n & 0x3f) as usize] as char);
        } else {
            out.push('=');
        }
    }
    out
}

#[cfg_attr(target_os = "android", allow(dead_code))]
pub fn base64_decode(input: &str) -> Result<Vec<u8>> {
    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !clean.len().is_multiple_of(4) {
        bail!("invalid base64 length");
    }
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    let (chunks, _) = clean.as_chunks::<4>();
    for chunk in chunks {
        let a = val(chunk[0]).ok_or_else(|| anyhow::anyhow!("invalid base64 byte"))?;
        let b = val(chunk[1]).ok_or_else(|| anyhow::anyhow!("invalid base64 byte"))?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2]).ok_or_else(|| anyhow::anyhow!("invalid base64 byte"))?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3]).ok_or_else(|| anyhow::anyhow!("invalid base64 byte"))?;
                out.push((c << 6) | d);
            }
        }
    }
    Ok(out)
}
