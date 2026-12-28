#!/usr/bin/env bash
# Build the Rust/Leptos (WebAssembly) web client into apps/web/dist.
#
# Prerequisites:
#   rustup target add wasm32-unknown-unknown
#   wasm-bindgen CLI 0.2.130 (must match the `wasm-bindgen` crate version):
#     curl -sSL -o /tmp/wb.tar.gz https://github.com/wasm-bindgen/wasm-bindgen/releases/download/0.2.130/wasm-bindgen-0.2.130-x86_64-unknown-linux-musl.tar.gz
#     tar xzf /tmp/wb.tar.gz -C /tmp
#     mkdir -p ~/.local/bin && cp /tmp/wasm-bindgen-0.2.130-x86_64-unknown-linux-musl/wasm-bindgen ~/.local/bin/
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$HOME/.cargo/bin:$HOME/.local/bin:$PATH"

WEB_CRATE="$ROOT/apps/web"
DIST="$WEB_CRATE/dist"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"
WB_VERSION="0.2.130"

if ! command -v wasm-bindgen >/dev/null 2>&1; then
  echo "wasm-bindgen CLI not found; install wasm-bindgen $WB_VERSION first:" >&2
  echo "  curl -sSL -o /tmp/wb.tar.gz https://github.com/wasm-bindgen/wasm-bindgen/releases/download/${WB_VERSION}/wasm-bindgen-${WB_VERSION}-x86_64-unknown-linux-musl.tar.gz" >&2
  echo "  tar xzf /tmp/wb.tar.gz -C /tmp && mkdir -p ~/.local/bin && cp /tmp/wasm-bindgen-${WB_VERSION}-x86_64-unknown-linux-musl/wasm-bindgen ~/.local/bin/" >&2
  exit 1
fi

echo "==> building agentbridge-web (wasm32-unknown-unknown, release)"
CARGO_TARGET_DIR="$TARGET_DIR" cargo build --release --target wasm32-unknown-unknown --manifest-path "$WEB_CRATE/Cargo.toml"

WASM="$TARGET_DIR/wasm32-unknown-unknown/release/agentbridge_web.wasm"
if [ ! -f "$WASM" ]; then
  echo "wasm artifact not found at $WASM" >&2
  exit 1
fi

rm -rf "$DIST"
mkdir -p "$DIST"
echo "==> running wasm-bindgen"
wasm-bindgen --target web --out-dir "$DIST" --out-name agentbridge_web "$WASM"
cp "$WEB_CRATE/index.html" "$WEB_CRATE/style.css" "$DIST/"
cp "$WEB_CRATE/manifest.webmanifest" "$WEB_CRATE/sw.js" "$WEB_CRATE/icon.svg" "$DIST/"
echo "==> web client built: $DIST"
ls -la "$DIST"