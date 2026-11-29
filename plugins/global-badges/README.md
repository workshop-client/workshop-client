# Global Badges

> [!WARNING]
> **Work in Progress (WIP):** This plugin is under active development as part of Workshop Client. Profile rendering, badge animations, and settings behavior are still being refined.

A sandboxed WebAssembly plugin for Workshop Client that displays community badges from Equibadges on user profiles.

## Features

- Preserves Discord's official badges and skips official Discord entries from community data.
- Filters duplicate and invalid badge images; excludes BadgeVault by default.
- Fetches and caches badge data in the background (6-hour disk cache, 30-second retry on failure) without blocking profile rendering.
- Configurable **Badge Source** and **BadgeVault** toggles under its plugin card in Workshop Settings.
- Does not modify `/users/@me/badges` or send synthetic badge IDs back to Discord.

## Requirements & Notes

- Badge artwork preparation uses the host image service and currently requires `curl`, ImageMagick, `ffmpeg`, and `timeout` installed on the system.
- On a cold start, you may need to reopen a user profile once the initial background fetch finishes.
- HTTPS host permissions are declared in `manifest.json`.

## Building

Requires a Rust toolchain with the `wasm32-unknown-unknown` target:

```sh
cargo build --manifest-path plugins/global-badges/Cargo.toml --target wasm32-unknown-unknown --release
cp plugins/global-badges/target/wasm32-unknown-unknown/release/workshop_global_badges.wasm plugins/global-badges/plugin.wasm
cargo build --release
```
