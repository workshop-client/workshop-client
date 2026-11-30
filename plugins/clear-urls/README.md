# Clear URLs

> **Work in progress.** URL rules and plugin behavior may change as Workshop Client develops.

A sandboxed WebAssembly plugin for Workshop Client that strips tracking parameters from URLs in both outgoing and incoming messages while preserving host-scoped rules, fragments, and non-tracking query parameters.

## Building

Requires a Rust toolchain with the `wasm32-unknown-unknown` target:

```sh
cargo build --manifest-path plugins/clear-urls/Cargo.toml --target wasm32-unknown-unknown --release
cp plugins/clear-urls/target/wasm32-unknown-unknown/release/workshop_clear_urls.wasm plugins/clear-urls/plugin.wasm
```

You can quickly check URL transforms with the Workshop CLI:

```sh
cargo run -- transform plugins/clear-urls/plugin.wasm 'https://example.com/?utm_source=example&a=1'
```

See [docs/plugin-api.md](../../docs/plugin-api.md) for details on the message transform ABI.
