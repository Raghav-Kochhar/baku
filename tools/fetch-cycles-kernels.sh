#!/usr/bin/env bash
# Cycles' precompiled CUDA and OptiX kernels from the official Blender 5.4.0 alpha 19b49268ac05 Linux build, checked
# against the SHA-256 blender.org publishes for it, into <dir>/5.4/scripts/addons_core/cycles/lib:
# a PORTABLE_BLENDER_DIR for build-blender.sh, which builds no GPU kernels itself
# (WITH_CYCLES_CUDA_BINARIES=OFF) and fails without these.
#
# usage: tools/fetch-cycles-kernels.sh <dir>
set -euo pipefail

URL="https://cdn.builder.blender.org/download/daily/blender-5.4.0-alpha+main.19b49268ac05-linux.x86_64-release.tar.xz"
SHA256="80b124868b8bc11ff8c72b9a8309e1bb19016d368b19116483b12cc673ee335c"
KERNELS="5.4/scripts/addons_core/cycles/lib"

[ $# -eq 1 ] || { echo "usage: $0 <dir>" >&2; exit 2; }
dir=$1
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

# Daily builds rotate out of the index. A cached archive must pass the same digest.
if [ -n "${BAKU_BLENDER_ARCHIVE:-}" ]; then
  archive="$BAKU_BLENDER_ARCHIVE"
else
  archive="$tmp/blender.tar.xz"
  curl -fsSL --retry 3 -o "$archive" "$URL"
fi
echo "$SHA256  $archive" | sha256sum -c --quiet -
mkdir -p "$dir"
tar -xJf "$archive" -C "$dir" --strip-components=1 --wildcards \
  "*/$KERNELS/kernel_sm_*.cubin.zst" "*/$KERNELS/kernel_compute_*.ptx.zst" "*/$KERNELS/kernel_optix*.ptx.zst" \
  "*/$KERNELS/kernel_gfx*.fatbin.zst"
echo "Cycles kernels: $(find "$dir/$KERNELS" -type f | wc -l) files in $dir/$KERNELS"