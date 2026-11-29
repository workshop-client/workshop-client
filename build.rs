use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
};

const BUNDLED: &[(&str, &str)] = &[
    ("clear-urls", "workshop_clear_urls"),
    ("global-badges", "workshop_global_badges"),
    ("petpet", "workshop_petpet"),
];

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(env::var("OUT_DIR").unwrap());
    let wasm_target_dir = out_dir.join("wasm-target");

    let local_cargo = manifest_dir.join(".local/cargo/bin/cargo");
    let use_local = local_cargo.is_file() && env::var_os("WORKSHOP_USE_SYSTEM_CARGO").is_none();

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
        let assets_dir = plugin_dir.join("assets");
        if assets_dir.is_dir() {
            println!("cargo:rerun-if-changed={}", assets_dir.display());
        }

        let mut cmd = if use_local {
            let mut c = Command::new(&local_cargo);
            c.env("RUSTUP_HOME", manifest_dir.join(".local/rustup"));
            c.env("CARGO_HOME", manifest_dir.join(".local/cargo"));
            c.env("RUSTC", manifest_dir.join(".local/cargo/bin/rustc"));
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
