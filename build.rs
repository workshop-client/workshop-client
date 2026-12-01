use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const BUNDLED: &[(&str, &str)] = &[
    ("clear-urls", "workshop_clear_urls"),
    ("global-badges", "workshop_global_badges"),
    ("petpet", "workshop_petpet"),
    ("reviewdb", "workshop_reviewdb"),
];

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    emit_git_hash(&manifest_dir);
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let wasm_target_dir = out_dir.join("wasm-target");

    let local_cargo =
        manifest_dir.join(format!(".local/cargo/bin/cargo{}", env::consts::EXE_SUFFIX));
    let use_local = local_cargo.is_file() && env::var_os("WORKSHOP_USE_SYSTEM_CARGO").is_none();

    println!("cargo:rerun-if-env-changed=WORKSHOP_USE_SYSTEM_CARGO");
    println!("cargo:rerun-if-changed=sdk/Cargo.toml");
    println!("cargo:rerun-if-changed=sdk/src");

    for (dir, crate_name) in BUNDLED {
        let plugin_dir = manifest_dir.join("plugins").join(dir);
        println!(
            "cargo:rerun-if-changed={}",
            plugin_dir.join("Cargo.toml").display()
        );
        println!(
            "cargo:rerun-if-changed={}",
            plugin_dir.join("manifest.json").display()
        );
        println!(
            "cargo:rerun-if-changed={}",
            plugin_dir.join("src").display()
        );
        println!(
            "cargo:rerun-if-changed={}",
            plugin_dir.join("Cargo.lock").display()
        );
        let assets_dir = plugin_dir.join("assets");
        if assets_dir.is_dir() {
            println!("cargo:rerun-if-changed={}", assets_dir.display());
        }

        let mut cmd = if use_local {
            let mut c = Command::new(&local_cargo);
            c.env("RUSTUP_HOME", manifest_dir.join(".local/rustup"));
            c.env("CARGO_HOME", manifest_dir.join(".local/cargo"));
            c.env(
                "RUSTC",
                manifest_dir.join(format!(".local/cargo/bin/rustc{}", env::consts::EXE_SUFFIX)),
            );
            c.env_remove("RUSTC_WRAPPER");
            c.env_remove("RUSTC_WORKSPACE_WRAPPER");
            c
        } else {
            let mut c = Command::new(env::var("CARGO").unwrap_or_else(|_| "cargo".to_owned()));
            c.env_remove("RUSTC_WORKSPACE_WRAPPER");
            c
        };

        // Clear target-specific cross-compilation env vars so wasm32 builds cleanly
        // even when the parent build targets Android or another OS.
        for key in ["RUSTFLAGS", "CARGO_ENCODED_RUSTFLAGS", "CARGO_BUILD_TARGET"] {
            cmd.env_remove(key);
        }

        let status = cmd
            .args([
                "build",
                "--locked",
                "--manifest-path",
                &plugin_dir.join("Cargo.toml").to_string_lossy(),
                "--target",
                "wasm32-unknown-unknown",
                "--release",
                "--target-dir",
                &wasm_target_dir.to_string_lossy(),
            ])
            .status()
            .unwrap_or_else(|err| panic!("failed to run cargo for plugin {dir}: {err}"));

        assert!(
            status.success(),
            "failed to compile WASM plugin `{dir}` (ensure `rustup target add wasm32-unknown-unknown` is installed)"
        );

        let built = wasm_target_dir
            .join("wasm32-unknown-unknown/release")
            .join(format!("{crate_name}.wasm"));
        let dest = out_dir.join(format!("{dir}.wasm"));
        copy_if_changed(&built, &dest);
    }
}

fn copy_if_changed(src: &Path, dst: &Path) {
    let bytes =
        fs::read(src).unwrap_or_else(|err| panic!("missing built wasm {}: {err}", src.display()));
    if fs::read(dst).ok().as_deref() != Some(bytes.as_slice()) {
        fs::write(dst, bytes)
            .unwrap_or_else(|err| panic!("failed writing {}: {err}", dst.display()));
    }
}

fn emit_git_hash(manifest_dir: &Path) {
    let git_dir = manifest_dir.join(".git");
    let head_path = git_dir.join("HEAD");
    if head_path.is_file() {
        println!("cargo:rerun-if-changed={}", head_path.display());
        if let Ok(head) = fs::read_to_string(&head_path)
            && let Some(ref_rel) = head.trim().strip_prefix("ref: ")
        {
            let ref_path = git_dir.join(ref_rel.trim());
            if ref_path.is_file() {
                println!("cargo:rerun-if-changed={}", ref_path.display());
            }
            let packed = git_dir.join("packed-refs");
            if packed.is_file() {
                println!("cargo:rerun-if-changed={}", packed.display());
            }
        }
    }
    let hash = Command::new("git")
        .args(["rev-parse", "--short=7", "HEAD"])
        .current_dir(manifest_dir)
        .output()
        .ok()
        .filter(|out| out.status.success())
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=WORKSHOP_GIT_HASH={hash}");
}
