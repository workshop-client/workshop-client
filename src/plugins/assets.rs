//! Generic bounded image conversion/cache, served only on authenticated loopback URLs.
use anyhow::{Context, Result, bail};
use std::net::IpAddr;
#[cfg(not(target_os = "android"))]
use std::{
    collections::HashMap,
    io::{Read, Write},
    net::{TcpListener, TcpStream, ToSocketAddrs},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
#[cfg(not(target_os = "android"))]
struct Asset {
    url: String,
    format: String,
    width: u32,
    height: u32,
    path: PathBuf,
    lock: Mutex<()>,
}
#[cfg(not(target_os = "android"))]
struct Server {
    port: u16,
    token: String,
    assets: Mutex<HashMap<String, Arc<Asset>>>,
}
#[cfg(not(target_os = "android"))]
static SERVER: OnceLock<Server> = OnceLock::new();
pub fn start() -> Result<()> {
    #[cfg(target_os = "android")]
    {
        return Ok(());
    }
    #[cfg(not(target_os = "android"))]
    if SERVER.get().is_some() {
        return Ok(());
    }
    #[cfg(not(target_os = "android"))]
    {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let mut random = [0; 16];
        getrandom::fill(&mut random)
            .map_err(|err| anyhow::anyhow!("generating asset token: {err}"))?;
        let token = random.iter().map(|byte| format!("{byte:02x}")).collect();
        SERVER
            .set(Server {
                port: listener.local_addr()?.port(),
                token,
                assets: Mutex::new(HashMap::new()),
            })
            .map_err(|_| anyhow::anyhow!("asset server already initialized"))?;
        let (sender, receiver) = std::sync::mpsc::sync_channel::<TcpStream>(128);
        let receiver = Arc::new(Mutex::new(receiver));
        for _ in 0..8 {
            let receiver = receiver.clone();
            std::thread::Builder::new()
                .name("workshop-image".into())
                .spawn(move || {
                    loop {
                        let stream = receiver
                            .lock()
                            .unwrap_or_else(|error| error.into_inner())
                            .recv();
                        let Ok(stream) = stream else {
                            break;
                        };
                        let _ = serve(stream);
                    }
                })?;
        }
        std::thread::Builder::new()
            .name("workshop-assets".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    if sender.send(stream).is_err() {
                        break;
                    }
                }
            })?;
        Ok(())
    }
}
pub fn register(
    id: &str,
    url: &str,
    format: &str,
    width: u32,
    height: u32,
    allowed: &[String],
) -> Result<String> {
    validate_url(url, allowed)?;
    if !["png", "gif", "mp4"].contains(&format)
        || !(1..=256).contains(&width)
        || !(1..=256).contains(&height)
    {
        bail!("unsupported image conversion");
    }
    #[cfg(target_os = "android")]
    {
        let _ = id;
        return Ok(url.to_owned());
    }
    #[cfg(not(target_os = "android"))]
    {
        let server = SERVER.get().context("image service unavailable")?;
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        (3u8, id, url, format, width, height).hash(&mut hash);
        let key = format!("{:016x}.{format}", hash.finish());
        let base = crate::settings::config::cache_dir().join("images");
        let mut assets = server.assets.lock().unwrap_or_else(|e| e.into_inner());
        if assets.len() >= 4096 && !assets.contains_key(&key) {
            bail!("image registry full");
        }
        assets.entry(key.clone()).or_insert_with(|| {
            Arc::new(Asset {
                url: url.into(),
                format: format.into(),
                width,
                height,
                path: base.join(&key),
                lock: Mutex::new(()),
            })
        });
        Ok(format!(
            "http://127.0.0.1:{}/{}/{}",
            server.port, server.token, key
        ))
    }
}
pub fn owns(url: &str) -> bool {
    #[cfg(target_os = "android")]
    {
        url.starts_with("https://")
    }
    #[cfg(not(target_os = "android"))]
    SERVER.get().is_some_and(|server| {
        url.starts_with(&format!(
            "http://127.0.0.1:{}/{}/",
            server.port, server.token
        ))
    })
}
fn validate_url<'a>(url: &'a str, allowed: &[String]) -> Result<&'a str> {
    let authority = url
        .strip_prefix("https://")
        .context("image HTTPS required")?
        .split('/')
        .next()
        .unwrap_or("");
    if authority.is_empty()
        || authority.contains(['@', ':'])
        || !authority
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
        || authority == "localhost"
        || authority.ends_with(".local")
        || authority.parse::<IpAddr>().is_ok()
    {
        bail!("invalid image host");
    }
    if !allowed.iter().any(|host| host == "*" || host == authority) {
        bail!("image host permission missing");
    }
    Ok(authority)
}
#[cfg(not(target_os = "android"))]
fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            !ip.is_private()
                && !ip.is_loopback()
                && !ip.is_link_local()
                && !ip.is_unspecified()
                && !ip.is_multicast()
                && !ip.is_broadcast()
                && ip.octets()[0] != 0
        }
        IpAddr::V6(ip) => {
            !ip.is_loopback()
                && !ip.is_unspecified()
                && !ip.is_multicast()
                && !ip.is_unique_local()
                && !ip.is_unicast_link_local()
                && ip.to_ipv4_mapped().is_none()
        }
    }
}
#[cfg(not(target_os = "android"))]
fn run_converter(command: &mut std::process::Command) -> Result<std::process::ExitStatus> {
    use std::{process::Stdio, time::Instant};

    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).spawn()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            return Ok(child.wait()?);
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[cfg(not(target_os = "android"))]
fn convert(asset: &Asset) -> Result<Vec<u8>> {
    let _guard = asset.lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(bytes) = std::fs::read(&asset.path)
        && !bytes.is_empty()
        && bytes.len() <= 1024 * 1024
    {
        return Ok(bytes);
    }
    let host = validate_url(&asset.url, &["*".into()])?;
    let address = (host, 443)
        .to_socket_addrs()?
        .find(|address| public(address.ip()))
        .context("image host has no public address")?;
    let pin = match address.ip() {
        IpAddr::V4(ip) => format!("{host}:443:{ip}"),
        IpAddr::V6(ip) => format!("{host}:443:[{ip}]"),
    };
    std::fs::create_dir_all(asset.path.parent().unwrap())?;
    let input = asset
        .path
        .with_extension(format!("{}.input", std::process::id()));
    let output = asset
        .path
        .with_extension(format!("{}.tmp.{}", std::process::id(), asset.format));
    let animation_input = input.with_extension("frames.gif");
    let result = (|| -> Result<Vec<u8>> {
        let status = std::process::Command::new("curl")
            .args([
                "--fail",
                "--silent",
                "--show-error",
                "--proto",
                "=https",
                "--max-time",
                "12",
                "--max-filesize",
                "8388608",
                "--resolve",
                &pin,
                "--output",
            ])
            .arg(&input)
            .arg("--")
            .arg(&asset.url)
            .status()?;
        if !status.success() {
            bail!("image download failed");
        }
        let conversion = if asset.format == "mp4" {
            // FFmpeg cannot reliably decode animated WebP. ImageMagick expands
            // its frames first and preserves their delays in an intermediate GIF.
            let frames = run_converter(
                std::process::Command::new("magick")
                    .args([
                        "-limit", "memory", "64MiB", "-limit", "disk", "64MiB", "-limit", "area",
                        "4MP",
                    ])
                    .arg(format!("{}[0-119]", input.display()))
                    .args([
                        "-coalesce",
                        "-resize",
                        &format!("{}x{}>", asset.width, asset.height),
                        "-layers",
                        "Optimize",
                    ])
                    .arg(&animation_input),
            )?;
            if !frames.success() {
                bail!("animation frame conversion failed");
            }
            let filter = format!(
                "scale={}:{}:force_original_aspect_ratio=decrease,pad={}:{}:(ow-iw)/2:(oh-ih)/2:color=0x202024,format=yuv420p",
                asset.width, asset.height, asset.width, asset.height
            );
            run_converter(
                std::process::Command::new("ffmpeg")
                    .args([
                        "-v",
                        "error",
                        "-nostdin",
                        "-threads",
                        "1",
                        "-filter_threads",
                        "1",
                        "-i",
                    ])
                    .arg(&animation_input)
                    .args([
                        "-an",
                        "-vf",
                        &filter,
                        "-t",
                        "12",
                        "-frames:v",
                        "120",
                        "-c:v",
                        "libx264",
                        "-preset",
                        "veryfast",
                        "-movflags",
                        "+faststart",
                        "-y",
                    ])
                    .arg(&output),
            )?
        } else {
            let mut result = None;
            // Keep animations when possible, reducing output resolution before
            // falling back to one frame. Source decoding has its own limits.
            let attempts = if asset.format == "gif" {
                vec![(asset.width.min(128), true), (64, true), (64, false)]
            } else {
                vec![(asset.width, false)]
            };
            for (width, animated) in attempts {
                let height = (asset.height * width / asset.width).max(1);
                let source = format!(
                    "{}{}",
                    input.display(),
                    if animated { "[0-119]" } else { "[0]" }
                );
                let mut command = std::process::Command::new("magick");
                command.args([
                    "-limit", "memory", "64MiB", "-limit", "disk", "256MiB", "-limit", "area",
                    "4MP",
                ]);
                command.arg(source);
                if animated {
                    command.arg("-coalesce");
                }
                command.args(["-resize", &format!("{width}x{height}"), "-strip"]);
                if asset.format == "gif" {
                    command.args(["-colors", "128", "-layers", "Optimize"]);
                }
                let conversion = run_converter(command.arg(&output))?;
                let fits = conversion.success()
                    && std::fs::metadata(&output)
                        .is_ok_and(|metadata| metadata.len() > 0 && metadata.len() <= 1024 * 1024);
                result = Some(conversion);
                if fits {
                    if asset.format == "gif" && !animated {
                        eprintln!("[workshop] oversized animation used still-frame fallback");
                    }
                    break;
                }
            }
            result.context("image conversion attempt missing")?
        };
        if !conversion.success() {
            bail!("image conversion failed");
        }
        let bytes = std::fs::read(&output)?;
        if bytes.is_empty() || bytes.len() > 1024 * 1024 {
            bail!("converted image too large");
        }
        std::fs::rename(&output, &asset.path)?;
        Ok(bytes)
    })();
    let _ = std::fs::remove_file(animation_input);
    let _ = std::fs::remove_file(input);
    let _ = std::fs::remove_file(output);
    result
}
#[cfg(not(target_os = "android"))]
fn serve(mut stream: TcpStream) -> Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut input = Vec::new();
    while input.len() < 4096 && !input.windows(2).any(|bytes| bytes == b"\r\n") {
        let mut chunk = [0; 512];
        let length = stream.read(&mut chunk)?;
        if length == 0 {
            break;
        }
        input.extend_from_slice(&chunk[..length]);
    }
    let request = std::str::from_utf8(&input)?;
    let server = SERVER.get().context("server missing")?;
    let (method, path) = request
        .lines()
        .next()
        .and_then(|line| line.split_once(' '))
        .and_then(|(method, rest)| rest.split_once(' ').map(|(path, _)| (method, path)))
        .unwrap_or(("", ""));
    if !["GET", "HEAD"].contains(&method) {
        stream.write_all(
            b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
        return Ok(());
    }
    let prefix = format!("/{}/", server.token);
    let key = path.strip_prefix(&prefix).unwrap_or("");
    let asset = server
        .assets
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(key)
        .cloned();
    if let Some(asset) = asset {
        match convert(&asset) {
            Ok(body) => {
                eprintln!(
                    "[workshop] prepared image served: format={} bytes={}",
                    asset.format,
                    body.len()
                );
                let range = request.lines().skip(1).find_map(|line| {
                    line.split_once(':')
                        .filter(|(key, _)| key.eq_ignore_ascii_case("range"))
                        .map(|(_, value)| value.trim())
                });
                let selected = range.and_then(|range| byte_range(range, body.len()));
                if range.is_some() && selected.is_none() {
                    stream.write_all(b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")?;
                    return Ok(());
                }
                let (start, end) = selected.unwrap_or((0, body.len() - 1));
                let content_type = if asset.format == "mp4" {
                    "video/mp4"
                } else if asset.format == "gif" {
                    "image/gif"
                } else {
                    "image/png"
                };
                write!(
                    stream,
                    "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n",
                    if selected.is_some() {
                        "206 Partial Content"
                    } else {
                        "200 OK"
                    },
                    content_type,
                    end - start + 1
                )?;
                if selected.is_some() {
                    write!(
                        stream,
                        "Content-Range: bytes {start}-{end}/{}\r\n",
                        body.len()
                    )?;
                }
                stream.write_all(b"\r\n")?;
                if method == "GET" {
                    stream.write_all(&body[start..=end])?;
                }
            }
            Err(error) => {
                eprintln!("[workshop] plugin image preparation failed: {error:#}");
                stream.write_all(
                    b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                )?;
            }
        }
    } else {
        stream.write_all(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )?;
    }
    Ok(())
}
#[cfg(not(target_os = "android"))]
fn byte_range(value: &str, len: usize) -> Option<(usize, usize)> {
    if len == 0 {
        return None;
    }
    let (start, end) = value.strip_prefix("bytes=")?.split_once('-')?;
    if start.is_empty() {
        let suffix = end.parse::<usize>().ok()?;
        return (suffix > 0).then_some((len.saturating_sub(suffix), len - 1));
    }
    let start = start.parse::<usize>().ok()?;
    let end = if end.is_empty() {
        len - 1
    } else {
        end.parse::<usize>().ok()?.min(len - 1)
    };
    (start <= end && start < len).then_some((start, end))
}
