#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
VERSION="4.1.1"
DEST="$ROOT/.tools/cmake"
DOWNLOAD_DIR="$ROOT/.tools/downloads"

if command -v cmake >/dev/null 2>&1; then
    echo "using system cmake: $(command -v cmake)"
    cmake --version | head -n 1
    exit 0
fi

if [ -x "$DEST/bin/cmake" ]; then
    echo "using project cmake: $DEST/bin/cmake"
    "$DEST/bin/cmake" --version | head -n 1
    exit 0
fi

case "$(uname -s)-$(uname -m)" in
    Darwin-arm64 | Darwin-x86_64) PLATFORM="macos-universal" ;;
    Linux-x86_64) PLATFORM="linux-x86_64" ;;
    Linux-aarch64) PLATFORM="linux-aarch64" ;;
    *)
        echo "unsupported host platform for automatic cmake install: $(uname -s)-$(uname -m)" >&2
        exit 1
        ;;
esac

ARCHIVE_NAME="cmake-${VERSION}-${PLATFORM}.tar.gz"
ARCHIVE="$DOWNLOAD_DIR/$ARCHIVE_NAME"
URL="https://github.com/Kitware/CMake/releases/download/v${VERSION}/${ARCHIVE_NAME}"

mkdir -p "$DOWNLOAD_DIR" "$ROOT/.tools"

if [ ! -s "$ARCHIVE" ] || ! tar -tzf "$ARCHIVE" >/dev/null 2>&1; then
    echo "downloading $URL"
    curl -fL --retry 3 -C - -o "$ARCHIVE" "$URL"
fi

TMP_DIR="$(mktemp -d "$ROOT/.tools/cmake-extract.XXXXXX")"
trap 'rm -rf "$TMP_DIR"' EXIT

echo "extracting $ARCHIVE"
tar -xzf "$ARCHIVE" -C "$TMP_DIR"
INNER="$TMP_DIR/cmake-${VERSION}-${PLATFORM}"
if [ -x "$INNER/CMake.app/Contents/bin/cmake" ]; then
    INNER="$INNER/CMake.app/Contents"
fi
if [ ! -x "$INNER/bin/cmake" ]; then
    echo "unexpected cmake archive layout: $INNER/bin/cmake not found" >&2
    exit 1
fi
rm -rf "$DEST"
mv "$INNER" "$DEST"

echo "installed cmake at $DEST"
"$DEST/bin/cmake" --version | head -n 1
