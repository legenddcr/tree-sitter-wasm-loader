#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$ROOT/.tools/cmake/bin:$PATH"

if [ ! -x "$ROOT/.tools/wasi-sdk/bin/clang" ]; then
    "$ROOT/scripts/bootstrap-tools.sh"
fi

mkdir -p "$ROOT/fixtures/wasm"

cargo run --quiet --manifest-path "$ROOT/Cargo.toml" -p ts-wasm-build -- build \
    --name json \
    --source "$ROOT/fixtures/grammars/json/src" \
    --output "$ROOT/fixtures/wasm/json.wasm" \
    --force

cargo run --quiet --manifest-path "$ROOT/Cargo.toml" -p ts-wasm-build -- build \
    --name toml \
    --source "$ROOT/fixtures/grammars/toml/src" \
    --output "$ROOT/fixtures/wasm/toml.wasm" \
    --force

echo "fixtures rebuilt"
