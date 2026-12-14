#!/usr/bin/env bash
# Native edit gates on a machine with the matching FFmpeg 8 SDK.
# BAKU_EDIT_FFMPEG=.../blender/lib/linux_x64/ffmpeg tools/test-edit.sh
set -euo pipefail
cd "$(dirname "$0")/.."
target=${CARGO_TARGET_DIR:-"$PWD/target"}
if [ -z "${BAKU_EDIT_LIB_DIR:-}" ]; then
  export BAKU_EDIT_LIB_DIR="$target/edit-codecs"
  tools/build-edit-codecs.sh "$BAKU_EDIT_LIB_DIR"
fi
cargo test --locked -p ba-frames -p ba-edit
cargo test --locked --release -p ba-edit --test codec --test masters -- --ignored
cargo test --locked --release -p ba-cli --test edit_conform -- --include-ignored
cargo build --locked --release -p ba-edit-fast
"$target/release/ba-edit-fast"
if [ "${1:-}" = --latency ]; then
  "$target/release/ba-edit-fast" --latency
fi
