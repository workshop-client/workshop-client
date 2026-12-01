use anyhow::{Result, bail};
use std::env;

#[cfg(feature = "developer-cli")]
use anyhow::Context;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use std::ffi::OsString;
#[cfg(any(
    feature = "developer-cli",
    all(target_os = "linux", target_arch = "x86_64")
))]
use std::path::Path;
#[cfg(feature = "developer-cli")]
use std::{fs, io::Read};

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[path = "launcher/linux.rs"]
mod linux;
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
use linux::{inspect, launch};

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        [] => print_help(),
        #[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
        [command, ..] if command == "launch" || command == "inspect" => {
            bail!("Phoenix AppImage launch and inspection require Linux x86-64");
        }
        #[cfg(feature = "developer-cli")]
        [command, path] if command == "run-plugin" => {
            let mut bytes = Vec::new();
            fs::File::open(path)
                .context("opening plugin")?
                .take(4 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)?;
            for line in workshop_client::run_plugin(&bytes)? {
                println!("[workshop] {line}");
            }
        }
        #[cfg(feature = "developer-cli")]
        [command, id, url, path] if command == "plugin-image" => {
            workshop_client::prepare_plugin_image(
                id.to_str().context("plugin id")?,
                url.to_str().context("image URL")?,
                Path::new(path),
            )?;
        }
        #[cfg(feature = "developer-cli")]
        [command, id, event] if command == "plugin-event" => {
            let id = id.to_str().context("plugin id must be UTF-8")?;
            let event = serde_json::from_str(event.to_str().context("event must be UTF-8")?)?;
            println!("{}", workshop_client::dispatch_plugin_event(id, event)?);
        }
        #[cfg(feature = "developer-cli")]
        [command, path, input] if command == "transform" => {
            let mut bytes = Vec::new();
            fs::File::open(path)?
                .take(4 * 1024 * 1024 + 1)
                .read_to_end(&mut bytes)?;
            println!(
                "{}",
                workshop_client::transform_text(
                    &bytes,
                    input.to_str().context("text must be UTF-8")?
                )?
            );
        }
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        [command, path] if command == "inspect" => inspect(Path::new(path))?,
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        [] => launch(None, &[])?,
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        [command, rest @ ..] if command == "launch" => {
            let (path, forwarded) = match rest.split_first() {
                Some((separator, forwarded)) if separator == "--" => (None, forwarded),
                Some((path, forwarded)) => (
                    Some(Path::new(path)),
                    forwarded
                        .strip_prefix(&[OsString::from("--")])
                        .unwrap_or(forwarded),
                ),
                None => (None, &[][..]),
            };
            launch(path, forwarded)?;
        }
        [command] if command == "--help" || command == "-h" => print_help(),
        _ => bail!("invalid command; use --help for available commands"),
    }
    Ok(())
}

fn print_help() {
    println!("Workshop Client");
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    println!(
        "\n  workshop-client [launch [Discord.AppImage] [-- discord arguments...]]\n  workshop-client inspect <Discord.AppImage>\n\nSet WORKSHOP_DISCORD_APPIMAGE to override the default AppImage.\nWorkshop settings and enabled WASM plugins load inside Phoenix."
    );
    #[cfg(feature = "developer-cli")]
    println!("\nDeveloper commands: run-plugin, transform, plugin-event, plugin-image");
}
