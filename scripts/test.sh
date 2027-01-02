#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$ROOT/.tools/cmake/bin:$PATH"
export REQUIRE_WASI_SDK=1

if [ ! -x "$ROOT/.tools/wasi-sdk/bin/clang" ] || ! command -v cmake >/dev/null 2>&1; then
    "$ROOT/scripts/bootstrap-tools.sh"
fi

cd "$ROOT"
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace --all-targets
