# Workshop Client

> [!WARNING]
> **Work in Progress (WIP):** Workshop Client is under active early development. Features, plugin APIs, and native hooks are incomplete and subject to breaking changes. The Linux launcher supports Discord Phoenix x64 build `0.1.0-dev.20261123093910.gb71ec80`.

A Discord Phoenix client mod with sandboxed WebAssembly (WASM) plugins.

Workshop launches Discord Phoenix through a native Linux loader (`libworkshop_client.so`) and runs WASM plugins inside the Phoenix process on a dedicated worker thread.

[Join the Workshop developer Discord](https://discord.gg/eTvYv95PCG)

## Bundled Plugins

- **[Clear URLs](plugins/clear-urls/README.md)** — Strips tracking parameters from outgoing and incoming message URLs.
- **[Global Badges](plugins/global-badges/README.md)** — Displays community badges from Equibadges on user profiles.

- **[PetPet](plugins/petpet/README.md)** — Generates a petting GIF with the `/petpet` command.
- **[ReviewDB](plugins/reviewdb/README.md)** — Adds an experimental Reviews tab to profiles.

Each plugin can be toggled and configured from **Workshop Settings → Plugins List**. Installing third-party plugins from the UI is not implemented yet.

## Getting Started

Close any running Phoenix instance first so Discord does not hand off to the existing process.

```sh
# Launch using the default Phoenix AppImage in ~/Applications
cargo run

# Launch a specific AppImage and forward arguments to Discord
cargo run -- launch /path/to/Discord.AppImage -- --help
```

### Environment Variables

- `WORKSHOP_DISCORD_APPIMAGE` — Path to the Discord Phoenix AppImage.
- `WORKSHOP_PLUGIN` — Path to an additional `.wasm` or `.wat` plugin to load alongside bundled plugins.
- `WORKSHOP_LOG` — Custom log file path (defaults to `target/debug/workshop.log`).
- `WORKSHOP_ACCESS_OVERRIDE=0` — Disables the in-memory override for the local account-availability screen (the AppImage on disk is never modified; server-side permissions and auth still apply).

### Developer Commands

```sh
cargo run -- run-plugin examples/hello/plugin.wat
cargo run -- inspect /path/to/Discord.AppImage
```

> [!NOTE]
> `cargo build` builds both the launcher and `libworkshop_client.so`—keep them together when copying builds. If the project path contains spaces, the launcher automatically stages the shared library under `~/.local/lib/workshop-client` for `LD_PRELOAD`.

## Windows development (x64)

Use the Rust MSVC toolchain with the Visual Studio C++ build tools and Windows SDK.
In PowerShell, build the standalone WASM host and run the example plugin:

```powershell
rustup target add wasm32-unknown-unknown
cargo build --locked
cargo run --locked -- run-plugin examples/hello/plugin.wat
```

The Windows build runs the developer CLI outside Discord. Phoenix launch, hooks,
and in-client UI still need Windows adapters. macOS is a future target.
Workshop stores Windows data under `%LOCALAPPDATA%\workshop-client`.
Network diagnostics use `curl.exe`. Image conversion also uses ImageMagick
(`magick.exe`) and FFmpeg (`ffmpeg.exe` for MP4) on `PATH`.

## Android Setup (ARM64)

Workshop Client can be built and patched into a standalone Android APK (`com.discord.workshop`, installed side-by-side with stock Discord) using [scripts/build-android.sh](scripts/build-android.sh).

### Prerequisites

- **Rust `aarch64-linux-android` target** (installed in `.local/rustup` / `.local/cargo`, or via `rustup target add aarch64-linux-android`)
- **Android NDK r27d** extracted at `.local/android-ndk/android-ndk-r27d`
- **Android SDK tools** on `PATH`: `aapt`, `apksigner`, and `adb`
- **APK startup patching tools** on `PATH`: Apktool 2.12.1, Python 3, `zip`, and `unzip`
- **Discord Phoenix Android split APKs** (`base.apk`, `config.arm64_v8a.apk`, `config.xxhdpi.apk`, `config.en.apk`) in `.local/apks/357200` (or set `WORKSHOP_ANDROID_APKS`)

### Build & Install via ADB

The bundled packager combines the split resources, prepares the manifest for standalone installation, and sets the package ID and display name to `com.discord.workshop` and **Workshop Client**. Phoenix startup and Workshop plugin loading require a compatible host build.

A shared dev signing keystore ([scripts/workshop.jks](scripts/workshop.jks)) and config ([scripts/signing.env](scripts/signing.env)) are included in the repository, so no keystore setup is required.

Enable **USB Debugging** on your Android device, connect it via USB, and verify it appears in `adb devices`. Then run:

```sh
# Build and sign target/android/workshop-client-arm64.apk
./scripts/build-android.sh

# Build, sign, and install com.discord.workshop over ADB
./scripts/build-android.sh --install
```

The standalone build selects Phoenix at startup regardless of the saved client
preference and loads the freshly built Workshop library when Phoenix starts.
The startup patch targets Android build `357200`.

### Install Workshop splits

If you already have a matching split set built as `com.discord.workshop` with
the Workshop loader included, install the four APKs in one ADB session:

```sh
WORKSHOP_ANDROID_APKS=/path/to/workshop-splits ./scripts/build-android.sh --install-splits
```

The script signs all four APKs with the same Workshop key and preserves the split
metadata. Stock Discord splits use `com.discord` and fail the package check.

### Installation errors

Keep stock Discord installed. The build checks that the merged APK has the
`com.discord.workshop` package ID and declares no required splits before signing.
If Android still reports that the APK is incompatible, collect the exact
installer error and the device's supported ABIs and SDK version:

```sh
adb install -r target/android/workshop-client-arm64.apk
adb shell getprop ro.product.cpu.abilist
adb shell getprop ro.build.version.sdk
```

### Android Environment Variables

- `WORKSHOP_ANDROID_APKS` — Directory containing the split APKs (defaults to `.local/apks/357200`).
- `WORKSHOP_PATCHER` — Optional path to override the built-in [tools/workshop-patcher](tools/workshop-patcher) binary.
- `WORKSHOP_SIGNING_ENV` — Path to the signing config file (defaults to `.local/keys/signing.env` if present, otherwise `scripts/signing.env`).

## Writing Plugins

Use the [Workshop SDK](sdk) to write Rust plugins for Linux and Android. Build a single `wasm32-unknown-unknown` module and use it on both hosts. The installed Workshop build determines which native integrations are available. Plugins written in other languages can call the same core WASM ABI.

```sh
rustup target add wasm32-unknown-unknown
cargo build --manifest-path examples/rust-plugin/Cargo.toml --target wasm32-unknown-unknown --release
plugin="$(realpath examples/rust-plugin/target/wasm32-unknown-unknown/release/workshop_hello.wasm)"
WORKSHOP_PLUGIN="$plugin" cargo run -- plugin-event "file:$plugin" '{"type":"settings"}'
```

See the [plugin API guide](docs/plugin-api.md) for setup, event hooks, and resource limits.

## Packaging (Linux x64)

```sh
scripts/package-linux.sh
```

Builds a compact, stripped distribution archive at `target/package/workshop-client-linux-x64.tar.gz` (omitting developer CLI commands and `.wat` support). Discord itself is not bundled. Global Badges image preparation currently requires `curl`, ImageMagick, `ffmpeg`, and `timeout` on the host system.

## Documentation & License

- [Plugin API](docs/plugin-api.md)
- [Phoenix Linux Notes](docs/phoenix-linux.md)
- [GNU General Public License v3.0 only](LICENSE)
