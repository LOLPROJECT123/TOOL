#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="0.1.0"
OS="$(uname -s | tr '[:upper:]' '[:lower:]')"
ARCH="$(uname -m)"
OUT_DIR="$ROOT/dist"
STAGE="$OUT_DIR/harness-${VERSION}-${OS}-${ARCH}"

echo "==> Building PWA & Web UI..."
(cd "$ROOT/web" && npm run build)

echo "==> Building harnessd release binary..."
(cd "$ROOT/gateway" && cargo build --release)

echo "==> Staging portable package..."
rm -rf "$STAGE"
mkdir -p "$STAGE/bin" "$STAGE/web" "$STAGE/adapters/cli" "$STAGE/adapters/node-sidecar" "$STAGE/docs"

cp "$ROOT/gateway/target/release/harnessd" "$STAGE/bin/harnessd"
cp -R "$ROOT/web/dist" "$STAGE/web/dist"
cp "$ROOT/adapters/cli/harness-cli.mjs" "$STAGE/adapters/cli/harness-cli.mjs"
cp "$ROOT/adapters/node-sidecar/index.mjs" "$STAGE/adapters/node-sidecar/index.mjs"
cp "$ROOT/docs/QUICKSTART.md" "$STAGE/docs/QUICKSTART.md"
cp "$ROOT/SECURITY.md" "$STAGE/SECURITY.md"
cp "$ROOT/README.md" "$STAGE/README.md"

ARCHIVE="$OUT_DIR/harness-${VERSION}-${OS}-${ARCH}.tar.gz"
tar -czf "$ARCHIVE" -C "$OUT_DIR" "harness-${VERSION}-${OS}-${ARCH}"
(cd "$OUT_DIR" && sha256sum "$(basename "$ARCHIVE")" > SHA256SUMS.txt)

echo "==> Package ready:"
ls -lh "$ARCHIVE" "$OUT_DIR/SHA256SUMS.txt"
cat "$OUT_DIR/SHA256SUMS.txt"
