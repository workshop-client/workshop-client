use anyhow::{Context, Result, bail};
use std::{
    env,
    ffi::OsString,
    fs,
    io::Read,
    os::unix::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};

pub(super) fn inspect(path: &Path) -> Result<()> {
    let file = fs::File::open(path).context("opening AppImage")?;
    let size = file.metadata()?.len();
    let mut header = [0u8; 12];
    (&file).read_exact(&mut header)?;
    if &header[..4] != b"\x7fELF" || &header[8..11] != b"AI\x02" {
        bail!("expected a type-2 ELF AppImage");
    }
    println!(
        "AppImage: {}\nSize: {size} bytes\nELF class: {}\nAppImage type: 2\nPhoenix hook compatibility: unverified",
        path.display(),
        header[4]
    );
    Ok(())
}

pub(super) fn launch(path: Option<&Path>, forwarded: &[OsString]) -> Result<()> {
    let path = match path {
        Some(path) => path.to_owned(),
        None => match env::var_os("WORKSHOP_DISCORD_APPIMAGE") {
            Some(path) => PathBuf::from(path),
            None => PathBuf::from(
                env::var_os("HOME").context("HOME is unset; pass an AppImage path")?,
            )
            .join(
                "Applications/discord-desktop-0.1.0-dev.20261123093910.gb71ec80-linux-x64.appimage",
            ),
        },
    };
    let path = path.canonicalize().with_context(|| {
        format!(
            "finding Discord AppImage at {}; pass a path or set WORKSHOP_DISCORD_APPIMAGE",
            path.display()
        )
    })?;
    inspect(&path)?;
    println!("[workshop] Launching Discord Phoenix");
    let loader = env::current_exe()?
        .with_file_name("libworkshop_client.so")
        .canonicalize()
        .context("finding Workshop loader; run cargo build --lib before launching")?;
    // ld.so treats spaces and colons as separators, even when shell-quoted.
    // Stage our library under a stable, separator-free temporary directory if needed.
    let loader = if loader
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .any(|byte| matches!(byte, b' ' | b':' | b'\t' | b'\n'))
    {
        let home = PathBuf::from(env::var_os("HOME").context("HOME is unset")?);
        let directory = home.join(".local/lib/workshop-client");
        fs::create_dir_all(&directory)?;
        let staged = directory.join("libworkshop_client.so");
        let temporary = directory.join(format!("loader-{}.tmp", std::process::id()));
        fs::copy(&loader, &temporary)?;
        fs::rename(temporary, &staged)?;
        staged
    } else {
        loader
    };
    if loader
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .any(|byte| byte.is_ascii_whitespace() || *byte == b':')
    {
        bail!(
            "loader path cannot contain whitespace or colons: {}",
            loader.display()
        );
    }
    let log = env::var_os("WORKSHOP_LOG")
        .map(PathBuf::from)
        .unwrap_or(env::current_exe()?.with_file_name("workshop.log"));
    let mut preload = loader.as_os_str().to_owned();
    if let Some(existing) = env::var_os("LD_PRELOAD") {
        preload.push(":");
        preload.push(existing);
    }
    println!("[workshop] Plugin log: {}", log.display());
    let error = Command::new(&path)
        .args(forwarded)
        .env("LD_PRELOAD", preload)
        .env("WORKSHOP_LOADER", &loader)
        .env("WORKSHOP_LOG", log)
        .exec();
    Err(error).with_context(|| format!("launching {}", path.display()))
}
