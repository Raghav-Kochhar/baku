#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-or-later
#
# build-usd-nopy.sh - reproducible Python-free / GL-free / X11-free / Vulkan-free
#                     OpenUSD 26.08 monolithic library (libusd_ms) for Baku's
#                     no-python branch.
#
# Why this exists
# ---------------
# Blender 5.4 ships a Python- and GL-enabled USD built into its dependency tree.
# A no-python Baku does not need (and must not carry) libpython, boost::python,
# libGL/libX11 or libvulkan, and it must not require a Python interpreter at
# build or run time. This script rebuilds USD 26.08 from the same upstream
# tarball with the same patches, the same internal namespace and the same
# dependency tree as Blender, but with every optional backend that pulls in
# Python / GL / X11 / Vulkan / Metal disabled.
#
# Result (identical ABI surface to Blender's USD, so both can coexist in one
# process thanks to the distinct internal namespace):
#   $WORKDIR/install/lib/libusd_ms.so      (Linux)
#   $WORKDIR/install/lib/libusd_ms.dylib   (macOS)
#   $WORKDIR/install/include/pxr/...       headers (namespace-rewritten)
#   $WORKDIR/install/lib/usd/*/plugInfo.json   plugin descriptors
#   $WORKDIR/install/plugin/...            plugin registry
#
# The build is done against an *overlay* dependency directory that symlinks every
# subdirectory of Blender's read-only lib dir except `usd`, which points at this
# build's install prefix. Nothing in Blender's tree is written to.
#
# Usage
#   ./build-usd-nopy.sh [-c|--clean] [-n|--no-verify] [-C|--configure-only] [-h|--help]
#
# Environment (explicit paths are never guessed; see the fallbacks below)
#   USD_TARBALL      upstream tarball. Default: $WORKDIR/usd-v26.08.tar.gz, then
#                    ~/work/usd-nogl-spike/usd-v26.08.tar.gz; otherwise fetched
#                    from GitHub. Its SHA-256 is pinned below and checked before
#                    any archive is extracted.
#   BLENDER_LIBDIR   Blender 5.4 prebuilt deps (read only). BASE_LIBDIR is
#                    accepted as an alias. When neither is set, a short list of
#                    known checkouts is tried; an explicit path that is not a
#                    complete lib/<platform> dir fails immediately.
#   BLENDER_SRC      Blender source tree, used to find PATCHDIR when PATCHDIR is
#                    not set ($BLENDER_SRC/build_files/build_environment/patches).
#   WORKDIR          build root. Default: ~/work/no-python/usd-nopy
#   CMAKE            CMake executable (default: cmake). On Linux, versions below
#                    3.27 use a pinned Kitware build under $WORKDIR/cmake.
#   PREFIX           install prefix. Default: $WORKDIR/install
#   LIBDIR_OVERLAY   drop-in lib dir with `usd` -> $PREFIX. OVERLAY_DIR is
#                    accepted as an alias. Default:
#                    <parent of WORKDIR>/libdir-nopy-<platform>
#   JOBS             parallel compile jobs. Default: 8 (Linux), 10 (macOS)
#   NICE_LEVEL       niceness for the build. Default: 19 (Linux), 10 (macOS)
#   PATCHDIR         Blender build_environment/patches (required: USD must be
#                    built without Boost, exactly like Blender's copy). When it
#                    is not set, BLENDER_SRC is consulted; without either the
#                    script fails instead of guessing a developer's home dir.
#
# Reproducibility notes
#   * Source is the pristine Pixar tarball (SHA-256 below, matching the MD5
#     Blender records as 333b9530b83bf74036af45d25bdaa4a0), verified before it
#     is extracted;
#     patched with the same seven patches Blender applies, in the same order,
#     plus removal of vk_mem_alloc.h (Blender does this too; the Vulkan patches
#     leave an empty file that would shadow the real header).
#   * Build type Release, -O2 -DNDEBUG, C++20, monolithic, shared.
#   * The full cmake command line is echoed and stored in $WORKDIR/build-report.txt.
#
# Known upstream behaviour (USD 26.08, not a bug in this recipe)
# --------------------------------------------------------------
# With GL, Metal and Vulkan all OFF, USD sets PXR_BUILD_GPU_SUPPORT=OFF
# (cmake/defaults/Options.cmake), and two plugins return early on that:
#   pxr/imaging/plugin/hioOiio/CMakeLists.txt    -> no OIIO image plugin
#   pxr/imaging/hioOpenVDB/CMakeLists.txt        -> no .vdb volume plugin
# PXR_BUILD_OPENIMAGEIO_PLUGIN=ON and PXR_ENABLE_OPENVDB_SUPPORT=ON are still
# passed (they are required to build Blender's own USD and keep the option set
# identical), but in a GL-free build neither file-format plugin is produced.
# Blender's reference GL-free spike has exactly the same content. If a consumer
# ever needs OIIO-backed image loading or .vdb reading without GL, the two
# early returns above are the only place to change.
#
# Also note: hioImageIO (macOS ImageIO backend) is additionally gated on
# PXR_BUILD_IMAGEIO_PLUGIN, which defaults OFF in this recipe, matching
# Blender's build.
#
# Using the result
# ----------------
# CMake:  set(CMAKE_PREFIX_PATH "$PREFIX;$BLENDER_LIBDIR/tbb;$BLENDER_LIBDIR/imath;$BLENDER_LIBDIR/materialx")
#         find_package(pxr REQUIRED)
#         target_link_libraries(app PRIVATE usd_ms)
#         The installed pxr headers include <tbb/...> and <MaterialX...>
#         directly, so those include dirs must be on the compile path too.
# Runtime: libusd_ms depends only on its Blender siblings (TBB, MaterialX,
#         OpenSubdiv) plus libc/libc++; point the loader at
#         $BLENDER_LIBDIR/{tbb,materialx,opensubdiv}/lib (Linux LD_LIBRARY_PATH,
#         macOS @rpath/DYLD_LIBRARY_PATH).
#
set -euo pipefail

USD_VERSION="26.08"
# SHA-256 of https://github.com/PixarAnimationStudios/OpenUSD/archive/v26.08.tar.gz
# (the tarball Blender 5.4 builds from; its MD5 is 333b9530b83bf74036af45d25bdaa4a0).
# Checked before ANY cached or freshly downloaded archive is extracted: a
# different source can change hunk counts, the ABI or the RPATH contract.
USD_SHA256="4bccbb95cddda1dbeef2f74a08b9456352f2aa91bfd4578c0c613009c7950149"
USD_URI="https://github.com/PixarAnimationStudios/OpenUSD/archive/v${USD_VERSION}.tar.gz"
USD_NAMESPACE="pxrBlender_v$(printf '%s' "$USD_VERSION" | tr '.' '_')"   # pxrBlender_v26_08

# Patches Blender 5.4 applies to USD 26.08, in this exact order.
PATCHES="usd.diff usd_core_profile.diff usd_ctor.diff usd_noboost.diff usd_no_vulkan_sdk.diff usd_storm_vulkan.diff usd_vulkan_headless_3931.diff"

DO_CLEAN=0
DO_VERIFY=1
CONFIGURE_ONLY=0

log()  { printf '[%s] %s\n' "$(date +%H:%M:%S)" "$*" >&2; }
warn() { printf '[%s] warning: %s\n' "$(date +%H:%M:%S)" "$*" >&2; }
die()  { printf 'error: %s\n' "$*" >&2; exit 1; }

usage() {
  # Print the leading comment block (everything before the first statement),
  # with the leading "# " stripped; no line range to keep in sync.
  awk 'NR > 1 && /^#/ { sub(/^# ?/, ""); print; next } NR > 1 { exit }' "$0"
  exit 0
}

for arg in "$@"; do
  case "$arg" in
    -c|--clean)          DO_CLEAN=1 ;;
    -n|--no-verify)      DO_VERIFY=0 ;;
    -C|--configure-only) CONFIGURE_ONLY=1 ;;
    -h|--help)           usage ;;
    *)              die "unknown argument: $arg" ;;
  esac
done

# ---------------------------------------------------------------------------
# platform
# ---------------------------------------------------------------------------
case "$(uname -s)" in
  Linux)
    PLATFORM="linux"
    PLATFORM_LIBS="linux_x64"
    SHLIB_EXT="so"
    DEFAULT_JOBS=8
    DEFAULT_NICE=19
    ;;
  Darwin)
    PLATFORM="macos"
    PLATFORM_LIBS="macos_arm64"
    SHLIB_EXT="dylib"
    DEFAULT_JOBS=10
    DEFAULT_NICE=10
    ;;
  *)
    die "unsupported platform: $(uname -s)"
    ;;
esac

WORKDIR="${WORKDIR:-$HOME/work/no-python/usd-nopy}"
mkdir -p "$WORKDIR"
WORKDIR="$(cd "$WORKDIR" && pwd)"
PREFIX="${PREFIX:-$WORKDIR/install}"
SRC_DIR="$WORKDIR/src"
BUILD_DIR="$WORKDIR/build"
# Drop-in Blender-style libdir next to the build root (not inside it): every
# dependency as a symlink, and `usd` -> our install prefix. That is the root a
# consumer (Baku, Blender's build system) points at instead of lib/<platform>.
OVERLAY="${LIBDIR_OVERLAY:-${OVERLAY_DIR:-$(dirname "$WORKDIR")/libdir-nopy-$PLATFORM_LIBS}}"
JOBS="${JOBS:-$DEFAULT_JOBS}"
NICE_LEVEL="${NICE_LEVEL:-$DEFAULT_NICE}"
REPORT="$WORKDIR/build-report.txt"

# ---------------------------------------------------------------------------
# locate Blender's read-only dependency tree
# ---------------------------------------------------------------------------
# An explicit path is authoritative: it is expanded to a real path and checked
# for the subdirectories the CMake below reads. No developer home directory is
# tried when one was given, so a typo fails here instead of half way through a
# build against the wrong tree.
libdir_ready() {
  local dir=$1 sub
  [ -d "$dir" ] || return 1
  for sub in openimageio materialx openvdb tbb imath; do
    [ -d "$dir/$sub" ] || return 1
  done
  return 0
}

find_libdir() {
  local explicit="${BLENDER_LIBDIR:-${BASE_LIBDIR:-}}" cand
  if [ -n "$explicit" ]; then
    [ -d "$explicit" ] || die "BLENDER_LIBDIR/BASE_LIBDIR is not a directory: $explicit"
    libdir_ready "$explicit" || die "incomplete Blender lib dir $explicit: expected openimageio/, materialx/, openvdb/, tbb/ and imath/ inside it (pass BLENDER_LIBDIR=\${BLENDER_SRC:-<blender source>}/lib/$PLATFORM_LIBS)"
    (cd "$explicit" && pwd -P)
    return
  fi
  for cand in \
      "$HOME/src/blender/lib/$PLATFORM_LIBS" \
      "$HOME/work/ba-macos/src/lib-$PLATFORM_LIBS" \
      "$HOME/work/fluid-ps/blender/lib/$PLATFORM_LIBS" \
      "$HOME/work/freestyle-native/src/blender/lib/$PLATFORM_LIBS" \
      "$HOME/work/cycles-native/src/blender/lib/$PLATFORM_LIBS"; do
    libdir_ready "$cand" && { (cd "$cand" && pwd -P); return; }
  done
  die "cannot find Blender's lib/$PLATFORM_LIBS (set BLENDER_LIBDIR)"
}

find_patchdir() {
  local cand
  if [ -n "${PATCHDIR:-}" ]; then
    [ -d "$PATCHDIR" ] || die "PATCHDIR is not a directory: $PATCHDIR"
    [ -f "$PATCHDIR/usd_noboost.diff" ] || die "PATCHDIR=$PATCHDIR does not contain usd_noboost.diff"
    (cd "$PATCHDIR" && pwd -P)
    return
  fi
  if [ -n "${BLENDER_SRC:-}" ]; then
    cand="$BLENDER_SRC/build_files/build_environment/patches"
    [ -f "$cand/usd_noboost.diff" ] || die "BLENDER_SRC=$BLENDER_SRC has no build_files/build_environment/patches/usd_noboost.diff (set PATCHDIR)"
    (cd "$cand" && pwd -P)
    return
  fi
  for cand in \
      "$HOME/src/blender/build_files/build_environment/patches" \
      "$HOME/work/ba-macos/src/blender/build_files/build_environment/patches" \
      "$HOME/work/freestyle-native/src/blender/build_files/build_environment/patches"; do
    [ -f "$cand/usd_noboost.diff" ] && { (cd "$cand" && pwd -P); return; }
  done
  printf '' # caller decides
}

BLENDER_LIBDIR="$(find_libdir)"
PATCHDIR="$(find_patchdir)"
[ -n "$PATCHDIR" ] || die "Blender's USD patches not found (set PATCHDIR or BLENDER_SRC); \
USD must be built with usd_noboost.diff because no Boost is available in lib/$PLATFORM_LIBS"

# ---------------------------------------------------------------------------
# hashing helpers and the prepared-source input identity
# ---------------------------------------------------------------------------
sha256_of() {
  if command -v sha256sum > /dev/null 2>&1; then
    sha256sum "$1" | awk '{ print $1 }'
  else
    shasum -a 256 "$1" | awk '{ print $1 }'
  fi
}

sha256_stream() {
  if command -v sha256sum > /dev/null 2>&1; then
    sha256sum | awk '{ print $1 }'
  else
    shasum -a 256 | awk '{ print $1 }'
  fi
}

# Everything that can change the prepared tree goes into the marker: the
# script itself, the pinned tarball, every Blender patch, the platform and the
# ABI namespace. A stale marker then re-prepares instead of reusing a tree that
# no longer matches the recipe (previously an empty touch marker was trusted
# across patch and script changes).
PATCH_SIGNATURE=""
for p in $PATCHES; do
  [ -f "$PATCHDIR/$p" ] || die "missing patch: $PATCHDIR/$p"
  PATCH_SIGNATURE="$PATCH_SIGNATURE $p=$(sha256_of "$PATCHDIR/$p")"
done
INPUTS_SHA256="$(
  printf '%s\n' \
    "usd_version=$USD_VERSION" \
    "usd_sha256=$USD_SHA256" \
    "platform=$PLATFORM/$PLATFORM_LIBS" \
    "namespace=$USD_NAMESPACE" \
    "script=$(sha256_of "$0")" \
    "patches=$PATCH_SIGNATURE" | sha256_stream
)"
MARKER="$SRC_DIR/.usd-nopy-prepared"

# ---------------------------------------------------------------------------
# locate the source tarball, verify it, never re-download what we have
# ---------------------------------------------------------------------------
verify_tarball() {
  local actual
  actual="$(sha256_of "$1")"
  [ "$actual" = "$USD_SHA256" ] || die "OpenUSD tarball $1 has SHA-256 $actual, expected $USD_SHA256: remove it and rerun to download the verified archive"
}

resolve_tarball() {
  local cand
  if [ -n "${USD_TARBALL:-}" ] && [ ! -f "$USD_TARBALL" ]; then
    die "USD_TARBALL is not a regular file: $USD_TARBALL"
  fi
  if [ -z "${USD_TARBALL:-}" ]; then
    for cand in "$WORKDIR/usd-v$USD_VERSION.tar.gz" \
                "$HOME/work/no-python/usd-v$USD_VERSION.tar.gz" \
                "$HOME/work/usd-nogl-spike/usd-v$USD_VERSION.tar.gz"; do
      [ -f "$cand" ] && { USD_TARBALL="$cand"; break; }
    done
  fi
  if [ -z "${USD_TARBALL:-}" ] || [ ! -f "$USD_TARBALL" ]; then
    mkdir -p "$WORKDIR"
    USD_TARBALL="$WORKDIR/usd-v$USD_VERSION.tar.gz"
    log "downloading $USD_URI"
    curl -fL --retry 3 -o "$USD_TARBALL.part" "$USD_URI"
    mv "$USD_TARBALL.part" "$USD_TARBALL"
  fi
  verify_tarball "$USD_TARBALL"
}

reuse_prepared() {
  local recorded
  [ -f "$MARKER" ] || return 1
  [ -d "$SRC_DIR/pxr" ] || { warn "marker present but $SRC_DIR/pxr is missing: re-preparing"; return 1; }
  recorded="$(sed -n 's/^inputs_sha256=//p' "$MARKER" | sed -n '1p')"
  [ -n "$recorded" ] || { warn "marker has no inputs_sha256: re-preparing"; return 1; }
  [ "$recorded" = "$INPUTS_SHA256" ] || {
    warn "prepared source inputs changed (script, patches, tarball, platform or namespace): re-preparing"
    return 1
  }
  return 0
}

log "platform       : $PLATFORM ($PLATFORM_LIBS)"
log "blender libdir : $BLENDER_LIBDIR"
log "patches        : $PATCHDIR"
log "tarball        : ${USD_TARBALL:-<resolved when the source is prepared>}"
log "workdir        : $WORKDIR"
log "prefix         : $PREFIX"
log "jobs / nice    : $JOBS / $NICE_LEVEL"
log "namespace      : $USD_NAMESPACE"
log "libdir overlay : $OVERLAY"

# ---------------------------------------------------------------------------
# 1. overlay dependency dir: every Blender dep as a symlink, `usd` -> our install
# ---------------------------------------------------------------------------
log "step 1/6: overlay libdir $OVERLAY"
mkdir -p "$OVERLAY" 2>/dev/null || mkdir -p "$OVERLAY"
shopt -s nullglob dotglob 2>/dev/null || true
for entry in "$BLENDER_LIBDIR"/*; do
  name="$(basename "$entry")"
  [ "$name" = "usd" ] && continue
  ln -sfn "$entry" "$OVERLAY/$name"
done
shopt -u nullglob dotglob 2>/dev/null || true
[ "$(readlink "$OVERLAY/usd" 2>/dev/null)" = "$PREFIX" ] || ln -sfn "$PREFIX" "$OVERLAY/usd"
mkdir -p "$PREFIX"

# ---------------------------------------------------------------------------
# 2. source tree + Blender patches
# ---------------------------------------------------------------------------
if [ "$DO_CLEAN" -eq 1 ]; then
  log "removing $SRC_DIR and $BUILD_DIR (--clean)"
  rm -rf "$SRC_DIR" "$BUILD_DIR"
fi

if reuse_prepared; then
  log "step 2/6: reusing prepared source tree $SRC_DIR (inputs ${INPUTS_SHA256:0:16})"
  USD_TARBALL="$(sed -n 's/^tarball=//p' "$MARKER" | sed -n '1p')"
  [ -n "$USD_TARBALL" ] || USD_TARBALL="<recorded in $MARKER>"
else
  resolve_tarball
  log "step 2/6: extracting $USD_TARBALL -> $SRC_DIR"
  rm -rf "$SRC_DIR"
  mkdir -p "$SRC_DIR"
  tar xzf "$USD_TARBALL" -C "$SRC_DIR" --strip-components=1

  # The archive is the pinned, verified upstream tree, so every patch must
  # apply cleanly: a reject is fatal rather than "already applied" or ignored.
  for p in $PATCHES; do
    log "  patch -p1 < $p"
    patch -p1 -d "$SRC_DIR" --batch < "$PATCHDIR/$p" || \
      die "patch $p did not apply to the verified OpenUSD $USD_VERSION source tree (see the .rej files under $SRC_DIR)"
  done
  rejected="$(find "$SRC_DIR" -name '*.rej' -print -quit)"
  [ -z "$rejected" ] || die "patch left a reject file: $rejected"

  # The Vulkan patches empty this header instead of deleting it; a stale empty
  # file would shadow the real one. Blender removes it explicitly.
  rm -f "$SRC_DIR/pxr/imaging/hgiVulkan/vk_mem_alloc.h"

  {
    printf 'inputs_sha256=%s\n' "$INPUTS_SHA256"
    printf 'tarball=%s\n' "$USD_TARBALL"
    printf 'tarball_sha256=%s\n' "$USD_SHA256"
    printf 'patches=%s\n' "$PATCH_SIGNATURE"
  } > "$MARKER"
fi

# ---------------------------------------------------------------------------
# 2b. honour the requested install RPATH
# ---------------------------------------------------------------------------
# USD 26.08's cmake/macros/Private.cmake hardcodes INSTALL_RPATH_USE_LINK_PATH TRUE and
# INSTALL_RPATH "${final}" ($ORIGIN/lib plus the absolute link dirs of MaterialX, OpenSubdiv and
# TBB), overriding the CMAKE_INSTALL_RPATH below. The installed library must search only its own
# $ORIGIN (Linux) / @loader_path (macOS) - exactly what Blender's own prebuilt libusd_ms.so does -
# so the file is patched before configure. The edit is not trusted on the first substitution:
# the upstream text is counted, the result is recounted, and the patched block must be exactly
# the set_target_properties block with the two adjacent lines. A changed upstream layout fails
# here instead of silently building an absolute RUNPATH that the release gate later rejects.
PRIVATE_CMAKE="$SRC_DIR/cmake/macros/Private.cmake"

fix_private_cmake_rpath() {
  local f="$PRIVATE_CMAKE" link final fixed_link fixed_final
  [ -f "$f" ] || die "expected $f in the OpenUSD source tree"
  count() { local n; n="$(grep -c "$1" "$f" || true)"; printf '%s' "${n:-0}"; }

  link="$(count 'INSTALL_RPATH_USE_LINK_PATH TRUE')"
  final="$(count 'INSTALL_RPATH "\${final}"')"
  fixed_link="$(count 'INSTALL_RPATH_USE_LINK_PATH FALSE')"
  fixed_final="$(count 'INSTALL_RPATH "\${CMAKE_INSTALL_RPATH}"')"

  if [ "$link" -eq 0 ] && [ "$final" -eq 0 ] && [ "$fixed_link" -eq 1 ] && [ "$fixed_final" -eq 1 ]; then
    log "step 2b/6: $PRIVATE_CMAKE already honours CMAKE_INSTALL_RPATH"
    return
  fi
  if [ "$link" -ne 1 ] || [ "$final" -ne 1 ]; then
    die "unexpected $f: expected exactly one 'INSTALL_RPATH_USE_LINK_PATH TRUE' and one 'INSTALL_RPATH \"\${final}\"', found $link and $final (upstream changed; re-derive the RPATH edit from the verified source)"
  fi

  log "step 2b/6: patching $PRIVATE_CMAKE (INSTALL_RPATH is \${CMAKE_INSTALL_RPATH}, no link path)"
  if [ "$(uname -s)" = Darwin ]; then
    sed -i '' \
      -e 's/INSTALL_RPATH_USE_LINK_PATH TRUE/INSTALL_RPATH_USE_LINK_PATH FALSE/' \
      -e 's|INSTALL_RPATH "${final}"|INSTALL_RPATH "${CMAKE_INSTALL_RPATH}"|' "$f"
  else
    sed -i \
      -e 's/INSTALL_RPATH_USE_LINK_PATH TRUE/INSTALL_RPATH_USE_LINK_PATH FALSE/' \
      -e 's|INSTALL_RPATH "${final}"|INSTALL_RPATH "${CMAKE_INSTALL_RPATH}"|' "$f"
  fi

  [ "$(count 'INSTALL_RPATH_USE_LINK_PATH TRUE')" -eq 0 ] || die "the RPATH edit left INSTALL_RPATH_USE_LINK_PATH TRUE in $f"
  [ "$(count 'INSTALL_RPATH "\${final}"')" -eq 0 ] || die "the RPATH edit left INSTALL_RPATH \"\${final}\" in $f"
  [ "$(count 'INSTALL_RPATH_USE_LINK_PATH FALSE')" -eq 1 ] || die "expected exactly one INSTALL_RPATH_USE_LINK_PATH FALSE in $f after the edit"
  [ "$(count 'INSTALL_RPATH "\${CMAKE_INSTALL_RPATH}"')" -eq 1 ] || die "expected exactly one INSTALL_RPATH \"\${CMAKE_INSTALL_RPATH}\" in $f after the edit"
  awk '
    /INSTALL_RPATH_USE_LINK_PATH FALSE/ { link = NR }
    /\{CMAKE_INSTALL_RPATH\}/              { fixed = NR }
    { line[NR] = $0 }
    END {
      if (link && fixed == link + 1 && line[link-1] ~ /PROPERTIES/) exit 0
      exit 1
    }' "$f" || die "the RPATH edit is not the expected set_target_properties block in $f"
}

fix_private_cmake_rpath

# ---------------------------------------------------------------------------
# 3. configure
# ---------------------------------------------------------------------------
CMAKE="${CMAKE:-cmake}"
command -v "$CMAKE" >/dev/null || die "cmake not found (add it to PATH)"
# OpenUSD 26.08 requires 3.27; Rocky 8 ships 3.26.5. Blender itself only needs 3.21.
cmake_version="$("$CMAKE" --version)"
[[ "$cmake_version" =~ ^cmake[[:space:]]version[[:space:]]([0-9]+)\.([0-9]+) ]] ||
  die "cannot determine the version of $CMAKE"
if (( BASH_REMATCH[1] < 3 || (BASH_REMATCH[1] == 3 && BASH_REMATCH[2] < 27) )); then
  # https://github.com/Kitware/CMake/releases/download/v3.31.6/cmake-3.31.6-SHA-256.txt
  arch="$(uname -m)"
  case "$PLATFORM-$arch" in
    linux-x86_64)  digest=5a1133ff103c71eb5120e2cc3de922733e7d8a26a98ae716397e8676adb367bf ;;
    linux-aarch64) digest=b4cc788d63112b2749b40627e719eb5d3b8ed8f00c36d77189f4019cfe64bc9e ;;
    *) die "OpenUSD requires CMake 3.27 or newer; update $CMAKE" ;;
  esac
  dist="cmake-3.31.6-linux-$arch"
  CMAKE="$WORKDIR/cmake/$dist/bin/cmake"
  if [ ! -x "$CMAKE" ]; then
    mkdir -p "$WORKDIR/cmake"
    (
      tmp="$(mktemp -d "$WORKDIR/cmake/.download.XXXXXXXX")"
      trap 'rm -rf "$tmp"' EXIT
      log "downloading $dist for OpenUSD"
      curl -fL --retry 3 -o "$tmp/cmake.tar.gz" \
        "https://github.com/Kitware/CMake/releases/download/v3.31.6/$dist.tar.gz"
      [ "$(sha256_of "$tmp/cmake.tar.gz")" = "$digest" ] || die "$dist SHA-256 mismatch"
      tar -xzf "$tmp/cmake.tar.gz" -C "$tmp"
      mv "$tmp/$dist" "$WORKDIR/cmake/"
    )
  fi
  log "using $CMAKE for OpenUSD"
fi
NINJA="${NINJA:-ninja}"
command -v "$NINJA" >/dev/null || die "ninja not found (add it to PATH)"

IMATH_LIB="$BLENDER_LIBDIR/imath/lib/libImath.$SHLIB_EXT"
[ -f "$IMATH_LIB" ] || die "missing $IMATH_LIB"

ARGS=(
  -G Ninja
  -Wno-dev
  -DCMAKE_BUILD_TYPE=Release
  -DCMAKE_CXX_STANDARD=20
  -DCMAKE_C_FLAGS_RELEASE="-O2 -DNDEBUG"
  -DCMAKE_CXX_FLAGS_RELEASE="-O2 -DNDEBUG"
  -DCMAKE_INSTALL_PREFIX="$PREFIX"
  -DBUILD_SHARED_LIBS=ON
  -DCMAKE_BUILD_WITH_INSTALL_RPATH=ON
  -DCMAKE_INSTALL_RPATH_USE_LINK_PATH=OFF
  -DCMAKE_INSTALL_RPATH="$( [ "$(uname -s)" = Darwin ] && printf '%s' '@loader_path' || printf '%s' '$ORIGIN' )"

  # ---- the point of this build -------------------------------------------
  -DPXR_BUILD_MONOLITHIC=ON
  -DPXR_ENABLE_PYTHON_SUPPORT=OFF
  -DPXR_ENABLE_GL_SUPPORT=OFF
  -DPXR_ENABLE_VULKAN_SUPPORT=OFF
  -DPXR_ENABLE_METAL_SUPPORT=OFF

  # ---- ABI: match Blender 5.4's bundled USD ------------------------------
  -DPXR_SET_INTERNAL_NAMESPACE="$USD_NAMESPACE"

  # ---- features we keep ---------------------------------------------------
  -DPXR_ENABLE_MATERIALX_SUPPORT=ON
  -DPXR_ENABLE_OPENVDB_SUPPORT=ON
  -DPXR_BUILD_OPENIMAGEIO_PLUGIN=ON
  -DPXR_BUILD_IMAGING=ON
  -DPXR_BUILD_USD_IMAGING=ON
  -DPXR_BUILD_USD_VALIDATION=ON

  # ---- features we drop ---------------------------------------------------
  -DPXR_BUILD_TESTS=OFF
  -DPXR_BUILD_EXAMPLES=OFF
  -DPXR_BUILD_TUTORIALS=OFF
  -DPXR_BUILD_USDVIEW=OFF
  -DPXR_BUILD_USD_TOOLS=OFF
  -DPXR_BUILD_DOCUMENTATION=OFF
  -DPXR_BUILD_PYTHON_DOCUMENTATION=OFF
  -DPXR_BUILD_ALEMBIC_PLUGIN=OFF
  -DPXR_BUILD_DRACO_PLUGIN=OFF
  -DPXR_BUILD_EMBREE_PLUGIN=OFF
  -DPXR_BUILD_OPENCOLORIO_PLUGIN=OFF
  -DPXR_BUILD_PRMAN_PLUGIN=OFF
  -DPXR_ENABLE_HDF5_SUPPORT=OFF
  -DPXR_ENABLE_OSL_SUPPORT=OFF
  -DPXR_ENABLE_PTEX_SUPPORT=OFF

  # ---- Blender's dependency tree (read only, via the overlay) ------------
  -DOPENSUBDIV_ROOT_DIR="$BLENDER_LIBDIR/opensubdiv"
  -DOpenSubdiv_ROOT_DIR="$BLENDER_LIBDIR/opensubdiv"
  -DOpenImageIO_ROOT="$BLENDER_LIBDIR/openimageio"
  -DMaterialX_ROOT="$BLENDER_LIBDIR/materialx"
  -DOPENVDB_LOCATION="$BLENDER_LIBDIR/openvdb"
  -DOPENEXR_LIBRARIES="$IMATH_LIB"
  -DOPENEXR_INCLUDE_DIR="$BLENDER_LIBDIR/imath/include"
  -DImath_DIR="$BLENDER_LIBDIR/imath/lib/cmake/Imath"
  -DTBB_DIR="$BLENDER_LIBDIR/tbb/lib/cmake/TBB"
  -DTBB_INCLUDE_DIRS="$BLENDER_LIBDIR/tbb/include"
  -DTBB_LIBRARIES="$BLENDER_LIBDIR/tbb/lib/libtbb.$SHLIB_EXT"
  -DTBB_LIBRARIES_DEBUG="$BLENDER_LIBDIR/tbb/lib/libtbb.$SHLIB_EXT"
  -DTBB_LIBRARIES_RELEASE="$BLENDER_LIBDIR/tbb/lib/libtbb.$SHLIB_EXT"
)

if [ "$PLATFORM" = "macos" ]; then
  ARGS+=(
    -DCMAKE_OSX_ARCHITECTURES=arm64
    -DCMAKE_OSX_DEPLOYMENT_TARGET=13.0
  )
fi

log "step 3/6: cmake configure"
mkdir -p "$BUILD_DIR"
log "  cmake ${ARGS[*]} -S $SRC_DIR -B $BUILD_DIR"
nice -n "$NICE_LEVEL" "$CMAKE" "${ARGS[@]}" -S "$SRC_DIR" -B "$BUILD_DIR"

if [ "$CONFIGURE_ONLY" -eq 1 ]; then
  log "--configure-only: stopping after configure"
  exit 0
fi

# ---------------------------------------------------------------------------
# 4. build
# ---------------------------------------------------------------------------
log "step 4/6: build (-j$JOBS, nice -n $NICE_LEVEL)"
START=$(date +%s)
nice -n "$NICE_LEVEL" "$CMAKE" --build "$BUILD_DIR" --parallel "$JOBS"
BUILD_SECONDS=$(( $(date +%s) - START ))
log "build finished in ${BUILD_SECONDS}s"

# ---------------------------------------------------------------------------
# 5. install
# ---------------------------------------------------------------------------
log "step 5/6: install -> $PREFIX"
nice -n "$NICE_LEVEL" "$CMAKE" --install "$BUILD_DIR"

# ---------------------------------------------------------------------------
# 6. verify: no Python, no GL, no X11, no Metal/Vulkan, relocatable RPATH,
#    and a complete resolved link closure
# ---------------------------------------------------------------------------
LIB="$PREFIX/lib/libusd_ms.$SHLIB_EXT"
[ -f "$LIB" ] || die "expected $LIB was not installed"

# A captured command with its status checked separately: never `cmd | grep -q`
# under pipefail (SIGPIPE turns a detection into a silent pass).
count_matches() { local n; n="$(printf '%s\n' "$1" | grep -cE "$2" || true)"; printf '%s' "${n:-0}"; }
sample_matches() { printf '%s\n' "$1" | grep -E "$2" | sed -n "1,$3p" || true; }
PY_SYM_RE='(^|[[:space:]])(_?Py[A-Z_]|BPY_|PyInit_|boost.*python)'

if [ "$PLATFORM" = "linux" ]; then
  # The installed prefix is checked on its own: no host LD_LIBRARY_PATH, no
  # preload, only the Blender dependency dirs this library is allowed to use.
  CLOSURE_PATH="$BLENDER_LIBDIR/materialx/lib:$BLENDER_LIBDIR/opensubdiv/lib:$BLENDER_LIBDIR/tbb/lib:$BLENDER_LIBDIR/openimageio/lib:$BLENDER_LIBDIR/openvdb/lib:$BLENDER_LIBDIR/imath/lib"
  DEPS="$(env -u LD_PRELOAD LD_LIBRARY_PATH="$CLOSURE_PATH" ldd "$LIB" 2>&1)" || die "ldd failed on $LIB"
  BANNED_RE='libX11|libGLX|libGL\.|libOpenGL|libvulkan|libpython[0-9.]*\.so|libboost_python[0-9]*'
  SYMBOLS="$(nm -D "$LIB" 2>&1)" || die "nm -D failed on $LIB"
  DEPS_CMD="ldd (isolated)"
  UNDEF_CMD="nm -D"
  if ! RPATH_DUMP="$(readelf -d "$LIB" 2>&1)"; then die "readelf -d failed on $LIB"; fi
  RUNPATH="$(printf '%s\n' "$RPATH_DUMP" | sed -n 's/.*\(RUNPATH\|RPATH\).*\[\(.*\)\].*/\2/p')"
  NOT_FOUND="$(printf '%s\n' "$DEPS" | grep -E 'not found' || true)"
  NOT_FOUND_COUNT="$(count_matches "$DEPS" 'not found')"
  RPATH_BAD="$(printf '%s\n' "${RUNPATH}" | tr ':' '\n' | grep -vE '^(@loader_path|@executable_path|\$ORIGIN|)$' || true)"
else
  DEPS="$(otool -L "$LIB" 2>&1)" || die "otool -L failed on $LIB"
  BANNED_RE='OpenGL|X11|libpython[0-9.]*\.dylib|/Python\.framework/|libboost_python|[Vv]ulkan|Metal'
  SYMBOLS="$(nm -g "$LIB" 2>&1)" || die "nm -g failed on $LIB"
  DEPS_CMD="otool -L"
  UNDEF_CMD="nm -g"
  if ! RPATH_DUMP="$(otool -l "$LIB" 2>&1)"; then die "otool -l failed on $LIB"; fi
  RUNPATH="$(printf '%s\n' "$RPATH_DUMP" | sed -n 's/^ *path \(.*\) (offset [0-9]*)$/\1/p' | paste -sd: -)"
  RPATH_BAD="$(printf '%s\n' "$RUNPATH" | tr ':' '\n' | grep -vE '^@loader_path$' || true)"

  # A real closure check: otool -L names every direct dependency by its install name, and the
  # link resolves only if each non-system one exists where the loader looks - beside libusd_ms
  # (its single @loader_path RUNPATH) or in the Blender dependency dirs this build links against
  # (the overlay is symlinks to them). The previous check looked at otool's output text and set
  # the unresolved count to 0, so a dependency that exists nowhere passed as "resolved".
  LIB_DIR="$(cd "$(dirname "$LIB")" && pwd -P)"
  resolve_dep() {  # install name -> resolved path on stdout; 1 when it resolves nowhere
    local dep=$1 base cand
    case "$dep" in
      /usr/lib/*|/System/*) printf '%s' "$dep"; return 0 ;;  # the OS's own dylibs
      /*) return 1 ;;                                        # build-host absolute path
    esac
    base="$(basename "$dep")"
    for cand in "$LIB_DIR/$base" "$PREFIX/lib/$base" "$OVERLAY/$base"; do
      if [ -e "$cand" ]; then printf '%s' "$cand"; return 0; fi
    done
    cand="$(find -L "$OVERLAY" -maxdepth 3 -name "$base" -print -quit 2>/dev/null || true)"
    if [ -n "$cand" ]; then printf '%s' "$cand"; return 0; fi
    return 1
  }
  NOT_FOUND=""
  NOT_FOUND_COUNT=0
  while IFS= read -r dep; do
    [ -n "$dep" ] || continue
    if ! resolve_dep "$dep" > /dev/null; then
      NOT_FOUND="$NOT_FOUND
$dep (resolves nowhere: not in $LIB_DIR, $PREFIX/lib or the $OVERLAY Blender dependency dirs)"
      NOT_FOUND_COUNT=$((NOT_FOUND_COUNT + 1))
    fi
  done < <(printf '%s\n' "$DEPS" | tail -n +2 | awk '{ print $1 }')
fi
# Any absolute /home/... or /Users/... inside a load path is a build-host leak.
case "$RUNPATH" in
  *'/home/'* | *'/Users/'*) RPATH_BAD="$RPATH_BAD
absolute build-host path in RUNPATH: $RUNPATH" ;;
esac
BANNED="$(printf '%s\n' "$DEPS" | grep -E "$BANNED_RE" || true)"
BANNED_COUNT="$(count_matches "$DEPS" "$BANNED_RE")"
SYMBOL_HITS="$(count_matches "$SYMBOLS" "$PY_SYM_RE")"
UNDEF="$(sample_matches "$SYMBOLS" "$PY_SYM_RE" 5)"
UNDEF_COUNT="$SYMBOL_HITS"
DEPS_COUNT="$(printf '%s\n' "$DEPS" | grep -c . || true)"

PLUGINS="$(find "$PREFIX/lib/usd" -name plugInfo.json 2>/dev/null | wc -l | tr -d ' ')"
HEADERS="$(find "$PREFIX/include/pxr" -name '*.h' 2>/dev/null | wc -l | tr -d ' ')"
SIZE_BYTES="$(wc -c < "$LIB" | tr -d ' ')"
SIZE_HUMAN="$(du -h "$LIB" | cut -f1)"

{
  printf 'OpenUSD %s - Python-free / GL-free / X11-free / Vulkan-free\n' "$USD_VERSION"
  printf 'platform        : %s (%s)\n' "$PLATFORM" "$(uname -m)"
  printf 'library         : %s\n' "$LIB"
  printf 'size            : %s bytes (%s)\n' "$SIZE_BYTES" "$SIZE_HUMAN"
  printf 'namespace       : %s\n' "$USD_NAMESPACE"
  printf 'prepared inputs : %s\n' "$INPUTS_SHA256"
  printf 'build seconds   : %s\n' "$BUILD_SECONDS"
  printf 'jobs / nice     : %s / %s\n' "$JOBS" "$NICE_LEVEL"
  printf 'link deps       : %s entries (%s)\n' "$DEPS_COUNT" "$DEPS_CMD"
  printf 'unresolved deps : %s\n' "$NOT_FOUND_COUNT"
  printf 'runpath         : %s\n' "${RUNPATH:-<none>}"
  printf 'banned deps     : %s (X11/GL/OpenGL/vulkan/python/boost_python)\n' "$BANNED_COUNT"
  printf 'python symbols  : %s (%s, defined and undefined)\n' "$UNDEF_COUNT" "$UNDEF_CMD"
  printf 'plugin descr.   : %s plugInfo.json under lib/usd\n' "$PLUGINS"
  printf 'headers         : %s headers under include/pxr\n' "$HEADERS"
  printf 'source tarball  : %s\n' "$USD_TARBALL"
  printf 'tarball sha256  : %s (pinned %s)\n' "$(sha256_of "$USD_TARBALL" 2>/dev/null || printf '<missing>')" "$USD_SHA256"
  printf 'blender libdir  : %s\n' "$BLENDER_LIBDIR"
  printf 'patches         : %s\n' "$PATCHDIR"
  printf 'patched with    : %s\n' "$(printf '%s' "$PATCHES")"
  printf 'cmake           : %s %s\n' "$("$CMAKE" --version | head -1)" "${ARGS[*]}"
} > "$REPORT"

cat "$REPORT"

if [ -n "$BANNED" ]; then
  warn "banned dependencies found:"; printf '%s\n' "$BANNED" >&2
fi
if [ -n "$UNDEF" ]; then
  warn "Python/boost::python symbols found:"; printf '%s\n' "$UNDEF" >&2
fi
if [ -n "$NOT_FOUND" ]; then
  warn "unresolved link dependencies found:"; printf '%s\n' "$NOT_FOUND" >&2
fi
if [ -n "$RPATH_BAD" ]; then
  warn "non-relocatable RUNPATH entries found:"; printf '%s\n' "$RPATH_BAD" >&2
fi

STATUS=0
[ "$BANNED_COUNT" -eq 0 ]    || { warn "FAIL: $BANNED_COUNT banned link dependencies"; STATUS=1; }
[ "$UNDEF_COUNT" -eq 0 ]     || { warn "FAIL: $UNDEF_COUNT Python symbols in the library"; STATUS=1; }
[ "$NOT_FOUND_COUNT" -eq 0 ] || { warn "FAIL: $NOT_FOUND_COUNT unresolved link dependencies"; STATUS=1; }
[ -z "$RPATH_BAD" ]          || { warn "FAIL: the library's RUNPATH is '${RUNPATH:-<none>}', not a single relocatable entry"; STATUS=1; }
[ "$PLUGINS" -gt 0 ]         || { warn "FAIL: no plugin descriptors in $PREFIX/lib/usd"; STATUS=1; }
[ "$HEADERS" -gt 0 ]         || { warn "FAIL: no headers in $PREFIX/include/pxr"; STATUS=1; }
case "$PLATFORM" in
  linux) expected_rpath='$ORIGIN' ;;
  macos) expected_rpath='@loader_path' ;;
  *)     expected_rpath='<unknown platform>' ;;
esac
[ "$RUNPATH" = "$expected_rpath" ] || { warn "FAIL: the library's RUNPATH is '${RUNPATH:-<none>}', expected '$expected_rpath'"; STATUS=1; }

if [ "$STATUS" -eq 0 ]; then
  log "step 6/6: verification passed - 0 banned deps, 0 Python symbols, 0 unresolved deps, RUNPATH=$RUNPATH"
elif [ "$DO_VERIFY" -eq 1 ]; then
  die "verification failed"
else
  warn "verification failed (ignored: --no-verify)"
fi

log "done: report written to $REPORT"