#!/usr/bin/env bash
# Builds the lib for a release (.github/workflows/release.yml) from pinned sources, and installs it
# into <install dir>:
# - Blender at build-blender.sh's BLENDER_TAG, refused unless it is BLENDER_COMMIT;
# - Blender's precompiled libraries at the commit that tree pins (its lib/<platform> submodule),
#   not the tip of their release branch;
# - on Linux, Cycles' CUDA and OptiX kernels from the official build (fetch-cycles-kernels.sh).
# build-blender.sh is then called with explicit paths - the only build entry point, exactly as a
# local cold build calls it - and builds/installs, with ccache when CCACHE names it. A
# Python/GL/X11/Vulkan-free OpenUSD is built there through tools/build-usd-nopy.sh.
#
# The release plan hashes the complete recipe in .github/release/lib-recipe-key.sh.
#
# usage: tools/ci-build-lib.sh <install dir>
# Environment: BA_CI_SRC (sources and build tree; default $RUNNER_TEMP/src), CCACHE, JOBS.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
[ $# -eq 1 ] || { echo "usage: $0 <install dir>" >&2; exit 2; }
install=$1
src="${BA_CI_SRC:-${RUNNER_TEMP:?set BA_CI_SRC or RUNNER_TEMP}/src}"
tag="$(sed -n 's/^BLENDER_TAG="\(.*\)"$/\1/p' "$here/build-blender.sh")"
commit="$(sed -n 's/^BLENDER_COMMIT="\(.*\)"$/\1/p' "$here/build-blender.sh")"
case "$(uname -s)" in
  Darwin) platform=macos_arm64 ;;
  *) platform=linux_x64 ;;
esac
mkdir -p "$src"

echo "lib recipe key sha256 ${LIB_RECIPE_KEY:-not set (local build)}"
git clone -q --depth 1 --branch "$tag" https://projects.blender.org/blender/blender.git "$src/blender"
actual="$(git -C "$src/blender" rev-parse HEAD)"
[ "$actual" = "$commit" ] || { echo "Blender $tag is $actual, not the pinned $commit" >&2; exit 1; }

# The precompiled libraries are LFS files: fetch the pinned commit's pointers, then the files in
# one batch.
libs="$src/blender/lib/$platform"
lib_commit="$(git -C "$src/blender" ls-tree HEAD "lib/$platform" | awk '{ print $3 }')"
[ -n "$lib_commit" ] || { echo "Blender $tag pins no lib/$platform" >&2; exit 1; }
git lfs install --skip-repo > /dev/null
git init -q "$libs"
git -C "$libs" remote add origin "https://projects.blender.org/blender/lib-$platform.git"
GIT_LFS_SKIP_SMUDGE=1 git -C "$libs" fetch -q --depth 1 origin "$lib_commit"
GIT_LFS_SKIP_SMUDGE=1 git -C "$libs" checkout -q FETCH_HEAD
git -C "$libs" -c lfs.concurrenttransfers=16 lfs pull
echo "lib/$platform at $lib_commit: $(du -sh "$libs" | cut -f1)"

if [ "$platform" = linux_x64 ]; then
  "$here/fetch-cycles-kernels.sh" "$src/blender-official"
  export PORTABLE_BLENDER_DIR="$src/blender-official"
fi

# The same entry point as a local cold build, with every path explicit: the source tree, the
# pinned dependency tree and the shim patch. build-blender.sh builds the Python/GL-free OpenUSD
# overlay through tools/build-usd-nopy.sh with LIBDIR_OVERLAY, BLENDER_LIBDIR and PATCHDIR under
# $src, so CI and a developer build cannot take different code paths or discover different trees.
repo="$(cd "$here/.." && pwd)"
BLENDER_SRC_ROOT="$src" BLENDER_DIR="$src/blender" BLENDER_LIBDIR="$libs" \
  BLENDER_BUILD_DIR="$src/build" BAKU_LIB_DIR="$install" \
  BAKU_PATCH="$repo/patches/blender-5.3-ba-lib.patch" \
  JOBS="${JOBS:-$(getconf _NPROCESSORS_ONLN)}" \
  "$here/build-blender.sh"

# The tree CI uploads must be the tree the gate passed: the builder ran the fail-closed gate after
# install, and this run repeats it read-only against the prefix (BAKU_SCAN_ONLY=1 writes nothing).
# It is the same check a developer runs, so a prefix that changed after the build, or an install
# whose required libraries/ABI exports are not there, fails here instead of in the release gate.
BAKU_SCAN_ONLY=1 BAKU_LIB_DIR="$install" "$here/build-blender.sh"

# The Linux release's source tree (including the pinned codec archives)
# is removed before the Rust binaries build. Link the opt-in SDK here.
if [ "$platform" = linux_x64 ]; then
  BAKU_EDIT_FFMPEG="$libs/ffmpeg" "$here/build-edit-codecs.sh" "$install/edit"
fi
