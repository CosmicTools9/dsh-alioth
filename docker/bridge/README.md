# docker/bridge — Linux `app_agent_verify_bridge` payload

This directory is copied into the image at build time (`/opt/alioth-bridge/`) and is
optional: the image builds fine with only `.gitkeep` present. When a Linux binary is
present it is installed as `/opt/alioth-bridge/app_agent_verify_bridge` and exposed via
`APPAGENT_VERIFY_BRIDGE_BIN`, with `/data/bridge-workspace` as the default
`APPAGENT_VERIFY_BRIDGE_ROOT`.

## Producing the binary

```sh
# macOS / Linux (uses Docker on macOS; native cargo on Linux)
node scripts/prepare-bridge-binary.ts

# CI / pre-built artifact
node scripts/prepare-bridge-binary.ts --from-linux-binary /path/to/app_agent_verify_bridge

# Validate an artifact (ELF magic, size, sha256)
node scripts/prepare-bridge-binary.ts --verify-artifact docker/bridge/app_agent_verify_bridge

# Force rebuild even if a valid ELF already exists
node scripts/prepare-bridge-binary.ts --force
```

The script reads the Rust channel from `<AliothMeta>/rust-toolchain.toml` (never a
hard-coded version), defaults `--meta-root` to `$ALIOTH_META_ROOT` or `../AliothMeta`,
and writes atomically (temp file + rename, mode 0755) to
`docker/bridge/app_agent_verify_bridge` (only `.gitkeep` and this README belong in
version control). `BRIDGE_RUST_IMAGE` overrides the Docker builder image
(default `rust:<channel>-slim`).
