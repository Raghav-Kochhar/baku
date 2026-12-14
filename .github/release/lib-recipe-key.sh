#!/usr/bin/env bash
# Run on Ubuntu in plan, before any repository build code runs. Hash the workflow itself
# so the image digest, runner OSes, GCC/MSVC majors and build flags cannot drift from the
# key. The builders pin Blender (including its dependency revisions), USD and kernels.
. "$(dirname "$0")/lib.sh"
case "$1" in linux-x64 | darwin-arm64 | windows-x64) ;; *) die "Unknown lib platform" ;; esac
export LC_ALL=C
{
  printf 'libbaku-v1 %s\n' "$1"
  sha256 .github/workflows/release.yml .github/release/lib-recipe-key.sh .github/release/lib-cache.sh \
    tools/build-blender.sh tools/build-blender.ps1 tools/build-usd-nopy.sh tools/build-usd-nopy.ps1 \
    tools/fetch-cycles-kernels.sh tools/ci-build-lib.sh tools/msvc.ps1 \
    tools/build-edit-codecs.sh crates/ba-edit/src/codec/sys.rs
  # Include paths as well as bytes, with no shell splitting of patch names.
  find patches ! -type d -print0 | sort -z | while IFS= read -r -d '' patch; do
    [ -f "$patch" ] && [ ! -L "$patch" ] || die "Expected a regular patch file"
    sha256 "$patch"
  done
} | sha256 | cut -c1-64
