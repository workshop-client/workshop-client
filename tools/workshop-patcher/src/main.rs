//! Workshop Android APK merger and loader packager.
mod access;
mod arsc;
mod bytes;
mod manifest;

use anyhow::{Context, Result, bail};
use std::{
    borrow::Cow,
    collections::HashSet,
    env,
    fs::{self, File},
    io::{Read, Write},
    path::PathBuf,
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

const RESOURCE_TABLE: &str = "resources.arsc";

#[derive(Debug)]
enum Error {
    Overflow,
    Truncated,
    Resources(String),
    Manifest(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Overflow => f.write_str("resource table offset exceeds 32 bits"),
            Self::Truncated => f.write_str("truncated resource table"),
            Self::Resources(message) | Self::Manifest(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for Error {}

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

fn merge_resource_tables(splits: &[PathBuf], package: Option<&str>) -> Result<Option<Vec<u8>>> {
    let mut base = Vec::new();
    let mut configs = Vec::new();
    for (index, path) in splits.iter().enumerate() {
        let mut archive = ZipArchive::new(File::open(path)?)?;
        match archive.by_name(RESOURCE_TABLE) {
            Ok(mut entry) if index == 0 => {
                entry.read_to_end(&mut base)?;
            }
            Ok(mut entry) => {
                let mut table = Vec::new();
                entry.read_to_end(&mut table)?;
                configs.push(Cow::Owned(table));
            }
            Err(zip::result::ZipError::FileNotFound) => {}
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        }
    }
    if configs.is_empty() && (package.is_none() || base.is_empty()) {
        return Ok(None);
    }
    if base.is_empty() {
        bail!("the first APK must contain the base resource table");
    }
    let merged = arsc::merge(&base, &configs, package).context("merging APK resource tables")?;
    Ok(Some(merged))
}

fn main() -> Result<()> {
    let args = parse_args()?;
    let rewrite_manifest = args.package.is_some() || args.label.is_some();

    if let Some(parent) = args.out.parent() {
        fs::create_dir_all(parent)?;
    }

    let merged_resources = merge_resource_tables(&args.splits, args.package.as_deref())?;

    let out_file =
        File::create(&args.out).with_context(|| format!("creating {}", args.out.display()))?;
    let mut writer = ZipWriter::new(out_file);
    let mut seen = HashSet::new();
    let mut buf = Vec::new();

    if let Some(loader_path) = &args.loader {
        let file_name = loader_path
            .file_name()
            .and_then(|n| n.to_str())
            .context("invalid loader filename")?;
        let target = format!("lib/arm64-v8a/{file_name}");
        let loader_bytes = fs::read(loader_path)
            .with_context(|| format!("reading loader {}", loader_path.display()))?;
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        writer.start_file(&target, options.with_alignment(16384))?;
        writer.write_all(&loader_bytes)?;
        seen.insert(target);
    }

    if let Some(resources) = merged_resources {
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        writer.start_file(RESOURCE_TABLE, options.with_alignment(4))?;
        writer.write_all(&resources)?;
        seen.insert(RESOURCE_TABLE.to_owned());
    }

    for (split_index, split_path) in args.splits.iter().enumerate() {
        let file =
            File::open(split_path).with_context(|| format!("opening {}", split_path.display()))?;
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

            buf.clear();
            entry.read_to_end(&mut buf)?;
            if name == access::LIBRARY {
                if env::var_os("WORKSHOP_ACCESS_OVERRIDE").as_deref()
                    == Some(std::ffi::OsStr::new("0"))
                {
                    println!("{name}: access override disabled");
                } else {
                    let address = access::apply(&mut buf)
                        .with_context(|| format!("patching {name}"))?;
                    println!("{name}: access evaluator {address:#x} returns true");
                }
            }

            if name == "AndroidManifest.xml" && rewrite_manifest {
                if split_index != 0 {
                    bail!("the first APK must contain AndroidManifest.xml");
                }
                buf = manifest::patch(
                    &buf,
                    args.package.as_deref().unwrap_or(manifest::ORIGINAL),
                    args.label.as_deref(),
                )
                .context("rewriting the base APK manifest")?;
            }

            let method = if name == RESOURCE_TABLE || name.ends_with(".so") {
                CompressionMethod::Stored
            } else {
                entry.compression()
            };

            let alignment = if name.ends_with(".so") { 16384 } else { 4 };
            let options = SimpleFileOptions::default()
                .compression_method(method)
                .with_alignment(alignment);
            writer.start_file(&name, options)?;
            writer.write_all(&buf)?;
        }
    }

    writer.finish()?;
    Ok(())
}
