//! Workshop Android APK merger and loader packager.
use anyhow::{Context, Result, bail};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{Read, Write},
    path::PathBuf,
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

struct Args {
    package: Option<String>,
    label: Option<String>,
    loader: Option<PathBuf>,
    out: PathBuf,
    splits: Vec<PathBuf>,
}

fn parse_args() -> Result<Args> {
    let mut args = std::env::args().skip(1);
    let mut merge = false;
    let mut package = None;
    let mut label = None;
    let mut loader = None;
    let mut out = None;
    let mut splits = Vec::new();

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--merge" => merge = true,
            "--package" => {
                package = Some(args.next().context("--package requires a value")?);
            }
            "--label" => {
                label = Some(args.next().context("--label requires a value")?);
            }
            "--loader" => {
                loader = Some(PathBuf::from(
                    args.next().context("--loader requires a value")?,
                ));
            }
            "--out" => {
                out = Some(PathBuf::from(
                    args.next().context("--out requires a value")?,
                ));
            }
            "-h" | "--help" => {
                println!(
                    "Usage: workshop-patcher --merge [--package <name>] [--label <label>] [--loader <lib.so>] --out <out.apk> <split.apk>..."
                );
                std::process::exit(0);
            }
            other if other.starts_with('-') => {
                bail!("unknown flag: {other}");
            }
            path => splits.push(PathBuf::from(path)),
        }
    }

    if !merge {
        bail!("--merge is required");
    }
    let out = out.context("--out is required")?;
    if splits.is_empty() {
        bail!("at least one split APK is required");
    }

    Ok(Args {
        package,
        label,
        loader,
        out,
        splits,
    })
}

fn is_stale_signature(name: &str) -> bool {
    if name == "stamp-cert-sha256" {
        return true;
    }
    if let Some(rest) = name.strip_prefix("META-INF/") {
        return rest == "MANIFEST.MF"
            || rest.ends_with(".SF")
            || rest.ends_with(".RSA")
            || rest.ends_with(".DSA")
            || rest.ends_with(".EC");
    }
    false
}

fn main() -> Result<()> {
    let args = parse_args()?;
    let _ = (&args.package, &args.label);

    if let Some(parent) = args.out.parent() {
        fs::create_dir_all(parent)?;
    }

    let out_file = File::create(&args.out)
        .with_context(|| format!("creating {}", args.out.display()))?;
    let mut writer = ZipWriter::new(out_file);
    let mut seen = HashSet::new();
    let mut buf = Vec::new();

    for split_path in &args.splits {
        let file = File::open(split_path)
            .with_context(|| format!("opening {}", split_path.display()))?;
        let mut archive = ZipArchive::new(file)
            .with_context(|| format!("reading zip {}", split_path.display()))?;

        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            if entry.is_dir() {
                continue;
            }
            let name = entry.name().to_owned();
            if is_stale_signature(&name) || !seen.insert(name.clone()) {
                continue;
            }

            let method = if name == "resources.arsc" || name.ends_with(".so") {
                CompressionMethod::Stored
            } else {
                entry.compression()
            };

            let options = SimpleFileOptions::default().compression_method(method);
            writer.start_file(&name, options)?;
            buf.clear();
            entry.read_to_end(&mut buf)?;
            writer.write_all(&buf)?;
        }
    }

    if let Some(loader_path) = &args.loader {
        let file_name = loader_path
            .file_name()
            .and_then(|n| n.to_str())
            .context("invalid loader filename")?;
        let target = format!("lib/arm64-v8a/{file_name}");
        if seen.insert(target.clone()) {
            let loader_bytes = fs::read(loader_path)
                .with_context(|| format!("reading loader {}", loader_path.display()))?;
            let options =
                SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
            writer.start_file(&target, options)?;
            writer.write_all(&loader_bytes)?;
        }
    }

    writer.finish()?;
    Ok(())
}
