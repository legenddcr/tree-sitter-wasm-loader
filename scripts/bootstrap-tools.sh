#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
export PATH="$ROOT/.tools/cmake/bin:$PATH"

"$ROOT/scripts/bootstrap-cmake.sh"
"$ROOT/scripts/bootstrap-wasi-sdk.sh"

echo "tool bootstrap complete"
