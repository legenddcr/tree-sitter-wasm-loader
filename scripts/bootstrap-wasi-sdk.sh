#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="34"
DEST="$ROOT/.tools/wasi-sdk"
DOWNLOAD_DIR="$ROOT/.tools/downloads"

if [ -x "$DEST/bin/clang" ]; then
    echo "wasi-sdk already installed at $DEST"
    "$DEST/bin/clang" --version | head -n 1
    exit 0
fi

case "$(uname -s)-$(uname -m)" in
    Darwin-arm64) PLATFORM="arm64-macos" ;;
    Darwin-x86_64) PLATFORM="x86_64-macos" ;;
    Linux-x86_64) PLATFORM="x86_64-linux" ;;
    Linux-aarch64) PLATFORM="arm64-linux" ;;
    *)
        echo "unsupported host platform: $(uname -s)-$(uname -m)" >&2
        exit 1
        ;;
esac

ARCHIVE_NAME="wasi-sdk-${VERSION}.0-${PLATFORM}.tar.gz"
ARCHIVE="$DOWNLOAD_DIR/$ARCHIVE_NAME"
URL="https://github.com/WebAssembly/wasi-sdk/releases/download/wasi-sdk-${VERSION}/${ARCHIVE_NAME}"

mkdir -p "$DOWNLOAD_DIR" "$ROOT/.tools"

if [ ! -s "$ARCHIVE" ] || ! tar -tzf "$ARCHIVE" >/dev/null 2>&1; then
    echo "downloading $URL"
    curl -fL --retry 3 -C - -o "$ARCHIVE" "$URL"
fi

TMP_DIR="$(mktemp -d "$ROOT/.tools/wasi-sdk-extract.XXXXXX")"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "extracting $ARCHIVE"
tar -xzf "$ARCHIVE" -C "$TMP_DIR"
INNER="$TMP_DIR/wasi-sdk-${VERSION}.0-${PLATFORM}"
if [ ! -x "$INNER/bin/clang" ]; then
    echo "unexpected wasi-sdk archive layout: $INNER/bin/clang not found" >&2
    exit 1
fi
rm -rf "$DEST"
mv "$INNER" "$DEST"

echo "installed wasi-sdk at $DEST"
"$DEST/bin/clang" --version | head -n 1
