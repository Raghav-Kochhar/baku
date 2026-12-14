#!/usr/bin/env bash
# Reproducible build recipe for the Baku library (Blender 5.4.0 alpha library + C ABI shim):
# libbaku.so on Linux, libbaku.dylib on macOS.
#
# Builds stock Blender 5.4.0 alpha (commit 19b49268ac05) as a shared library with:
# - WITH_BAKU_LIB=ON (exports ba_* C ABI symbols)
# - WITH_PYTHON=OFF: no CPython in the package. Scene scripts run in the confined Psychoscript VM
#   (script.run), the operators and exporters Blender writes in Python are native crates (bl_ops,
#   glTF, FBX, Cycles registration, Mantaflow, Freestyle style modules), and USD is the
#   Python/GL/X11-free OpenUSD 26.08 under BLENDER_LIBDIR.
# - USD, Alembic, OpenVDB, OpenSubdiv, OIDN, MaterialX, Fluid/Bullet/Jolt all ON. KTX is ON as
#   well: the patch no longer ties WITH_KTX to WITH_PYTHON, so bf_intern_ktx_bridge builds without
#   an interpreter (the glTF exporter needs it for KTX2 textures).
# - WITH_HEADLESS=ON (no windowing system, no audio; GHOST's headless system gives the offscreen
#   GPU context, so Blender initialises on any thread and outside a GUI session)
# - WITH_CODEC_FFMPEG=ON, WITH_AUDASPACE=ON, WITH_CODEC_SNDFILE=ON (movie files with their sound, as
#   stock: the headless preset turns them off; the precompiled libs are static, so nothing is
#   installed beside the library). No audio device: sound is only mixed down into movies.
# Linux: EEVEE on Vulkan, Cycles CUDA + OptiX. macOS: EEVEE and Cycles on Metal.
#
# Measured clean build time on 32-core Linux (28 Ninja jobs + ld.lld): ~6m 27s.
#
# Overrides: BLENDER_DIR (source tree, e.g. a git worktree), BLENDER_BUILD_DIR, BLENDER_LIBDIR
# (precompiled libs, to share one checkout between trees), BAKU_USD_WORKDIR (OpenUSD build root),
# CCACHE (compiler launcher), BAKU_PATCH (the patch file the source tree carries, default
# patches/blender-5.4-ba-lib.patch: applied when the tree is clean, verified by reverse apply when
# already present, refused when it neither applies nor reverses, and its sha256 built into the
# library, which ba_lib_patch() reports), BLENDER_CONFIGURE_ONLY=1 (stop after cmake),
# BAKU_SCAN_ONLY=1 (run only the Python-free gate against the existing install),
# BAKU_METAL_M5=0 (macOS: build the Baku-only control from a fresh Blender checkout).
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC_ROOT="${BLENDER_SRC_ROOT:-$HOME/src}"
BLENDER_DIR="${BLENDER_DIR:-${SRC_ROOT}/blender}"
OPTIX_DIR="${SRC_ROOT}/optix-dev"
BUILD_DIR="${BLENDER_BUILD_DIR:-${SRC_ROOT}/build-baku}"
INSTALL_DIR="${BAKU_LIB_DIR:-$HOME/opt/baku/lib}"
PORTABLE_BLENDER="${PORTABLE_BLENDER_DIR:-$HOME/opt/blender}"
JOBS="${JOBS:-28}"
PATCH_FILE="${BAKU_PATCH:-${REPO_ROOT}/patches/blender-5.4-ba-lib.patch}"
BLENDER_COMMIT="19b49268ac05cb5f3acdecb16927c0342a6836f8"
OPTIX_TAG="v8.1.0"
OPTIX_COMMIT="50021ea0af6d41609a97777ceebbdf1e1d34efe7"

case "$(uname -s)" in
  Darwin)
    # One SDK for the compiler's default sysroot (which xcrun matches to the running OS, possibly
    # the Command Line Tools') and Blender's CMAKE_OSX_SYSROOT (the active developer dir's).
    export SDKROOT="$(xcrun --sdk macosx --show-sdk-path)"
    PLATFORM_LIBS="macos_arm64"
    LIB_EXT="dylib"
    LIB_FILE="libbaku.dylib"
    PLATFORM_ARGS=(
      -DWITH_METAL_BACKEND=ON
      -DWITH_VULKAN_BACKEND=OFF
      -DWITH_CYCLES_DEVICE_METAL=ON
      -DWITH_CYCLES_DEVICE_CUDA=OFF
      -DWITH_CYCLES_DEVICE_OPTIX=OFF
      -DWITH_CYCLES_DEVICE_HIP=OFF
    )
    ;;
  *)
    PLATFORM_LIBS="linux_x64"
    LIB_EXT="so"
    LIB_FILE="libbaku.so"
    PLATFORM_ARGS=(
      # Blender 5.4 defaults to jemalloc on Linux. Its initial-exec TLS works for a
      # process linked at startup but can exhaust glibc's static TLS reserve on dlopen.
      -DWITH_MEM_JEMALLOC=OFF
      -DWITH_VULKAN_BACKEND=ON
      -DWITH_OPENGL_BACKEND=OFF
      -DWITH_CYCLES_DEVICE_CUDA=ON
      -DWITH_CYCLES_DEVICE_OPTIX=ON
      -DWITH_CYCLES_CUDA_BINARIES=OFF
      -DWITH_CUDA_DYNLOAD=ON
      -DOPTIX_ROOT_DIR="${OPTIX_DIR}"
      -DWITH_CYCLES_DEVICE_HIP=ON
      -DWITH_CYCLES_HIP_BINARIES=OFF
      -DWITH_CYCLES_DEVICE_HIPRT=OFF
      -DWITH_CYCLES_DEVICE_METAL=OFF
      -DWITH_GHOST_WAYLAND=OFF
      -DWITH_GHOST_X11=OFF
      -DCMAKE_SHARED_LINKER_FLAGS="-fuse-ld=lld"
      -DCMAKE_EXE_LINKER_FLAGS="-fuse-ld=lld"
    )
    ;;
esac
LIBDIR="${BLENDER_LIBDIR:-${BLENDER_DIR}/lib/${PLATFORM_LIBS}}"

# No CPython ships. WITH_PYTHON=OFF builds Blender without an interpreter: no 5.4/python tree, no
# libpython (static or shared), and no Python source under 5.4/. The build refuses rather than
# ship one, so a changed CMake default cannot put an interpreter back in the package.
#
# Fail-closed contract, every ELF/Mach-O file in the install:
#  * nm/readelf/otool/ldd output is captured first and the producer's exit status checked
#    separately. Never `cmd | grep -q` under `set -o pipefail`: when grep -q exits on a match the
#    producer takes SIGPIPE and the pipeline reports 141, silently turning a detection into a
#    pass in an `&&` list (reproduced on stock libusd_ms.so: 35+ Python symbols, exit 141).
#  * both defined and undefined dynamic symbols are inspected (`nm -D` on Linux, `nm -g` on
#    macOS; `-gU` would suppress the undefined imports that matter most here).
#  * each required library (libbaku, libusd_ms, bf_intern_ktx_bridge) must exist at its exact
#    runtime path, be a non-empty regular file with a valid ELF/Mach-O header, and export the ABI
#    symbols it is loaded for (ba_init + ba_abi_manifest, UsdStage, decodeFromFile + encodeToFile).
#    A decoy with the right name (a zero-byte file, a text file) is an error, and a gate that
#    inspected fewer than those three binaries is an error too: nothing inspected never passes.
#  * BAKU_SCAN_ONLY=1 is read-only: the gate only reads the install, never prunes it.
#  * dynamic dependencies are matched with versioned names (libpython3.13.so.1.0,
#    libpython3.13.dylib, Python.framework), and the required libraries' closures must resolve
#    completely in isolation.
count_matches() { local n; n="$(printf '%s\n' "$1" | grep -cE "$2" || true)"; printf '%s' "${n:-0}"; }
sample_matches() { printf '%s\n' "$1" | grep -E "$2" | sed -n "1,$3p" || true; }
is_binary() {
  local magic
  magic="$(head -c 4 "$1" 2>/dev/null | od -An -tx1 | tr -d ' \n')"
  case "${magic}" in
    7f454c46|cffaedfe|cefaedfe|cafebabe|feedface|feedfacf) return 0 ;;
  esac
  return 1
}

# The libraries the package cannot ship without, at the exact paths the loader uses. Both platforms
# install the flat WITH_BAKU_LIB layout (patches/blender-5.4-ba-lib.patch): the shim at the prefix
# root, OpenUSD and the native KTX bridge under lib/.
REQUIRED_LIBS=("libbaku.${LIB_EXT}" "lib/libusd_ms.${LIB_EXT}" "lib/libbf_intern_ktx_bridge.${LIB_EXT}")

# A required library is the exact runtime file, not a file whose name matches: a non-empty regular
# file with a valid ELF/Mach-O header that exports the symbols it is loaded for. The name-only
# check this replaces accepted three zero-byte decoys named libbaku.so, libusd_ms.so and
# libbf_intern_ktx_bridge.so and reported a Python-free install with 0 binaries inspected.
check_required_lib() {
  local rel=$1 path dump names req sym missing
  path="${INSTALL_DIR}/${rel}"
  case "${rel}" in
    libbaku.*)                     req='^ba_init$ ^ba_abi_manifest$' ;;
    lib/libusd_ms.*)               req='UsdStage' ;;
    lib/libbf_intern_ktx_bridge.*) req='^decodeFromFile$ ^encodeToFile$' ;;
    *)                             req='' ;;
  esac
  if [ ! -e "${path}" ]; then
    echo "ERROR: required library ${rel} is missing from ${INSTALL_DIR}" >&2
    return 1
  fi
  if [ ! -f "${path}" ]; then
    echo "ERROR: required library ${rel} is not a regular file" >&2
    return 1
  fi
  if [ ! -s "${path}" ]; then
    echo "ERROR: required library ${rel} is empty (0 bytes)" >&2
    return 1
  fi
  if ! is_binary "${path}"; then
    echo "ERROR: required library ${rel} is not an ELF/Mach-O binary" >&2
    return 1
  fi
  case "$(uname -s)" in
    Darwin)
      if ! dump="$(nm -g "${path}" 2>&1)"; then
        echo "ERROR: nm -g failed on ${rel}: $(printf '%s' "${dump}" | sed -n '1p')" >&2
        return 1
      fi
      ;;
    *)
      if ! dump="$(nm -D "${path}" 2>&1)"; then
        echo "ERROR: nm -D failed on ${rel}: $(printf '%s' "${dump}" | sed -n '1p')" >&2
        return 1
      fi
      ;;
  esac
  # Defined exports only (an undefined import is not an export); Mach-O's leading underscore is
  # stripped so one pattern matches both platforms.
  names="$(printf '%s\n' "${dump}" | awk 'NF >= 2 { t = $(NF - 1); if (t != "U" && t != "u" && t != "w" && t != "v") { n = $NF; sub(/^_/, "", n); print n } }')"
  missing=""
  for sym in ${req}; do
    [ "$(count_matches "${names}" "${sym}")" -gt 0 ] || missing="${missing} ${sym}"
  done
  if [ -n "${missing}" ]; then
    echo "ERROR: required library ${rel} does not export:$(printf '%s' "${missing}" | sed 's/\^//g; s/\$//g')" >&2
    return 1
  fi
  return 0
}

no_python() {
  local bad=0 checked=0 required=0 rel file syms deps n ldd_out base
  local sym_re
  sym_re='(^|[[:space:]])(_?Py[A-Z_]|BPY_|PyInit_|boost.*python)'
  [ -d "${INSTALL_DIR}" ] || { echo "ERROR: install dir ${INSTALL_DIR} does not exist" >&2; exit 1; }

  # Required libraries: exact runtime path, real ELF/Mach-O, actual ABI exports. Their absence
  # used to make the per-library checks silently no-ops.
  for rel in "${REQUIRED_LIBS[@]}"; do
    check_required_lib "${rel}" || bad=$((bad + 1))
  done

  while IFS= read -r -d '' file; do
    is_binary "${file}" || continue
    rel="${file#"${INSTALL_DIR}"/}"
    checked=$((checked + 1))
    base="$(basename "${file}")"
    required=0
    case "${base}" in
      libbaku.*|libusd_ms.*|libbf_intern_ktx_bridge.*) required=1 ;;
    esac

    case "$(uname -s)" in
      Darwin)
        if ! syms="$(nm -g "${file}" 2>&1)"; then
          echo "ERROR: nm -g failed on ${rel}: $(printf '%s' "${syms}" | sed -n '1p')" >&2
          bad=$((bad + 1)); continue
        fi
        n="$(count_matches "${syms}" "${sym_re}")"
        if [ "${n}" -gt 0 ]; then
          echo "ERROR: ${rel} has ${n} CPython/boost::python symbol(s), e.g.:" >&2
          sample_matches "${syms}" "${sym_re}" 3 | sed 's/^/  /' >&2
          bad=$((bad + 1))
        fi
        if ! deps="$(otool -L "${file}" 2>&1)"; then
          echo "ERROR: otool -L failed on ${rel}: $(printf '%s' "${deps}" | sed -n '1p')" >&2
          bad=$((bad + 1)); continue
        fi
        n="$(count_matches "${deps}" 'libpython[0-9.]*\.dylib|/Python\.framework/')"
        if [ "${n}" -gt 0 ]; then
          echo "ERROR: ${rel} links a Python library: $(sample_matches "${deps}" 'libpython[0-9.]*\.dylib|/Python\.framework/' 2 | tr -s ' ' | tr '\n' ' ')" >&2
          bad=$((bad + 1))
        fi
        ;;
      *)
        if ! syms="$(nm -D "${file}" 2>&1)"; then
          echo "ERROR: nm -D failed on ${rel}: $(printf '%s' "${syms}" | sed -n '1p')" >&2
          bad=$((bad + 1)); continue
        fi
        n="$(count_matches "${syms}" "${sym_re}")"
        if [ "${n}" -gt 0 ]; then
          echo "ERROR: ${rel} has ${n} CPython/boost::python symbol(s), e.g.:" >&2
          sample_matches "${syms}" "${sym_re}" 3 | sed 's/^/  /' >&2
          bad=$((bad + 1))
        fi
        if ! deps="$(readelf -d "${file}" 2>&1)"; then
          echo "ERROR: readelf -d failed on ${rel}: $(printf '%s' "${deps}" | sed -n '1p')" >&2
          bad=$((bad + 1)); continue
        fi
        n="$(count_matches "${deps}" 'NEEDED.*\[libpython[0-9.]*\.so')"
        if [ "${n}" -gt 0 ]; then
          echo "ERROR: ${rel} links libpython: $(sample_matches "${deps}" 'NEEDED.*\[libpython[0-9.]*\.so' 2 | tr -s ' ' | tr '\n' ' ')" >&2
          bad=$((bad + 1))
        fi
        if [ "${required}" -eq 1 ]; then
          if [ "${base}" = libbaku.so ] && [[ "${deps}" == *STATIC_TLS* ]]; then
            echo "ERROR: libbaku.so requires static TLS and may fail to load via dlopen" >&2
            bad=$((bad + 1))
          fi
          # libbaku.so links the bundled libvulkan.so.1 (WITH_VULKAN_BACKEND=ON), never X11/GL;
          # libusd_ms.so and libbf_intern_ktx_bridge.so must link neither X11/GL nor Vulkan.
          local ban_re='NEEDED.*\[(libX11|libGLX|libGL\.|libOpenGL|libvulkan)'
          case "${base}" in
            libbaku.*) ban_re='NEEDED.*\[(libX11|libGLX|libGL\.|libOpenGL)' ;;
          esac
          n="$(count_matches "${deps}" "${ban_re}")"
          if [ "${n}" -gt 0 ]; then
            echo "ERROR: ${rel} links banned graphics dep: $(sample_matches "${deps}" "${ban_re}" 2 | tr -s ' ' | tr '\n' ' ')" >&2
            bad=$((bad + 1))
          fi
          case "${deps}" in
            *NEEDED*)
              if ! ldd_out="$(env -u LD_LIBRARY_PATH ldd "${file}" 2>&1)"; then
                echo "ERROR: ldd failed on ${rel}: $(printf '%s' "${ldd_out}" | sed -n '1p')" >&2
                bad=$((bad + 1))
              else
                n="$(count_matches "${ldd_out}" 'not found')"
                if [ "${n}" -gt 0 ]; then
                  echo "ERROR: ${rel} has ${n} unresolved dependencies: $(sample_matches "${ldd_out}" 'not found' 3 | tr -s ' ' | tr '\n' ' ')" >&2
                  bad=$((bad + 1))
                fi
              fi
              ;;
          esac
        fi
        ;;
    esac
  done < <(find "${INSTALL_DIR}" \( -type f -o -type l \) -print0 2>/dev/null)

  # No Python payload anywhere: no interpreter tree, no libpython (including lib/lib/libpython*),
  # no Python source or caches. The single exemption is Blender's own SPDX license text.
  [ ! -e "${INSTALL_DIR}/5.4/python" ] || { echo "ERROR: 5.4/python exists: the lib ships an interpreter" >&2; bad=$((bad + 1)); }
  while IFS= read -r -d '' file; do
    rel="${file#"${INSTALL_DIR}"/}"
    case "${rel}" in
      lib/license/spdx/Python-2.0.txt) continue ;;
    esac
    echo "ERROR: Python payload in the install: ${rel}" >&2
    bad=$((bad + 1))
  done < <(find "${INSTALL_DIR}" \( -name '*.py' -o -name '*.pyc' -o -name '*.pyo' \
             -o -name 'libpython*' -o -name 'python3*' -o -name '__pycache__' \) -print0 2>/dev/null)

  # Nothing inspected must never pass: an empty or decoy-only install has no ELF/Mach-O file at
  # all, and the three required libraries are the floor this gate can be meaningful at.
  if [ "${checked}" -lt 3 ]; then
    echo "ERROR: only ${checked} ELF/Mach-O file(s) found in ${INSTALL_DIR}: at least the 3 required libraries must be inspected" >&2
    bad=$((bad + 1))
  fi

  if [ "${bad}" -ne 0 ]; then
    echo "FAIL: ${bad} Python-free gate violation(s) in ${INSTALL_DIR} (${checked} ELF/Mach-O file(s) checked)" >&2
    exit 1
  fi
  echo "No CPython: ${checked} ELF/Mach-O file(s) checked; libbaku.so/dylib, lib/libusd_ms and lib/libbf_intern_ktx_bridge present as ELF/Mach-O with their ABI exports; no Python symbols, libpython, .py payload, X11/GL/Vulkan deps or unresolved requirements."
}
if [ -n "${BAKU_SCAN_ONLY:-}" ]; then
  # Maintainer hook: run only the fail-closed gate against the existing INSTALL_DIR (used by the
  # gate's own positive and negative controls). It is strictly read-only: nothing is built,
  # installed or pruned, so pointing it at a real install (or a mount) cannot change the target.
  no_python
  exit 0
fi

export PATH="$HOME/.local/bin:$PATH"
mkdir -p "${SRC_ROOT}"

if [ ! -e "${BLENDER_DIR}/.git" ]; then
  git init -q "${BLENDER_DIR}"
  git -C "${BLENDER_DIR}" remote add origin https://projects.blender.org/blender/blender.git
  git -C "${BLENDER_DIR}" fetch --depth 1 origin "${BLENDER_COMMIT}"
  # Materialize Blender assets even when the host has no global LFS filters.
  git -C "${BLENDER_DIR}" lfs install --local
  GIT_LFS_SKIP_SMUDGE=1 git -C "${BLENDER_DIR}" checkout --detach FETCH_HEAD
  git -C "${BLENDER_DIR}" lfs pull --exclude='tests/**'
fi
ACTUAL_COMMIT="$(git -C "${BLENDER_DIR}" rev-parse HEAD)"
if [ "${ACTUAL_COMMIT}" != "${BLENDER_COMMIT}" ]; then
  echo "ERROR: Blender HEAD is ${ACTUAL_COMMIT}, expected pinned ${BLENDER_COMMIT}" >&2
  exit 1
fi

# The lib dir inside the source tree is cloned once; BLENDER_LIBDIR names a prepared one (a lane's
# overlay, a Python/GL/X11-free OpenUSD) and is used as it is.
if [ -z "${BLENDER_LIBDIR:-}" ]; then
  lib_commit="$(git -C "${BLENDER_DIR}" rev-parse "HEAD:lib/${PLATFORM_LIBS}")"
  if [ ! -e "${LIBDIR}/.git" ]; then
    git init -q "${LIBDIR}"
    git -C "${LIBDIR}" remote add origin "https://projects.blender.org/blender/lib-${PLATFORM_LIBS}.git"
    git -C "${LIBDIR}" fetch --depth 1 origin "$lib_commit"
    GIT_LFS_SKIP_SMUDGE=1 git -C "${LIBDIR}" checkout --detach FETCH_HEAD
  fi
  [ "$(git -C "${LIBDIR}" rev-parse HEAD)" = "$lib_commit" ] || {
    echo "Expected ${PLATFORM_LIBS} at $lib_commit in ${LIBDIR}" >&2
    exit 1
  }
  git -C "${LIBDIR}" lfs install --local
  git -C "${LIBDIR}" lfs pull
fi
[ -d "${LIBDIR}" ] || { echo "No lib dir at ${LIBDIR}: set BLENDER_LIBDIR to Blender's precompiled libs" >&2; exit 1; }

# discover_nodes.py runs at build time even with WITH_PYTHON=OFF. Rocky 8 may
# have no python3 on PATH; Blender's pinned dependencies include one.
build_python=""
for candidate in "$(command -v python3 || true)" "$LIBDIR"/python/bin/python3.[0-9]*; do
  [ -x "$candidate" ] && [[ "$candidate" != *-config ]] || continue
  if "$candidate" -B -c 'import os, re, sys; sys.exit(sys.version_info < (3, 9))' 2>/dev/null; then
    build_python="$candidate"
    break
  fi
done
[ -n "$build_python" ] || { echo "Blender node generation needs Python 3.9+ on PATH or in $LIBDIR/python/bin" >&2; exit 1; }
echo "Build-only Python for Blender node generation: $build_python"

# Blender's stock libusd_ms links Python (and X11/GL on Linux). If LIBDIR's USD still carries
# Python or X11/GL/Vulkan/Metal, build a Python/GL/X11/Vulkan/Metal-free OpenUSD v26.08 overlay
# via tools/build-usd-nopy.sh so WITH_PYTHON=OFF ships zero CPython and zero X11/GL dependencies.
# Captured output with its exit status checked separately: `nm ... | grep -q` under pipefail can
# exit 141 after an early match and silently turn the detection into a pass.
has_match() { local n; n="$(printf '%s\n' "$1" | grep -cE "$2" || true)"; [ "${n:-0}" -gt 0 ]; }

usd_needs_nopy() {
  local usd_lib syms deps
  case "${PLATFORM_LIBS}" in
    macos_arm64) usd_lib="${LIBDIR}/usd/lib/libusd_ms.dylib" ;;
    *)           usd_lib="${LIBDIR}/usd/lib/libusd_ms.so" ;;
  esac
  # A missing, empty or non-object USD is an error, never "it doesn't need replacing": returning 1
  # here would skip the Python-free overlay and link the build against whatever nameless file was
  # found. A probe that cannot run is an error for the same reason.
  [ -e "${usd_lib}" ] || { echo "ERROR: ${usd_lib} is missing: ${LIBDIR} is not a usable Blender lib dir" >&2; exit 1; }
  [ -f "${usd_lib}" ] || { echo "ERROR: ${usd_lib} is not a regular file" >&2; exit 1; }
  [ -s "${usd_lib}" ] || { echo "ERROR: ${usd_lib} is empty (0 bytes)" >&2; exit 1; }
  if ! is_binary "${usd_lib}"; then
    echo "ERROR: ${usd_lib} is not an ELF/Mach-O binary" >&2
    exit 1
  fi
  case "${PLATFORM_LIBS}" in
    macos_arm64)
      if ! syms="$(nm -g "${usd_lib}" 2>&1)"; then
        echo "ERROR: nm -g failed on ${usd_lib}: $(printf '%s' "${syms}" | sed -n '1p')" >&2
        exit 1
      fi
      has_match "${syms}" 'Py_|PyObject|PyInit_|boost.*python' && return 0
      if ! deps="$(otool -L "${usd_lib}" 2>&1)"; then
        echo "ERROR: otool -L failed on ${usd_lib}: $(printf '%s' "${deps}" | sed -n '1p')" >&2
        exit 1
      fi
      has_match "${deps}" 'OpenGL|libpython|Python\.framework|[Vv]ulkan|Metal' && return 0
      ;;
    *)
      if ! syms="$(nm -D "${usd_lib}" 2>&1)"; then
        echo "ERROR: nm -D failed on ${usd_lib}: $(printf '%s' "${syms}" | sed -n '1p')" >&2
        exit 1
      fi
      has_match "${syms}" 'Py_|PyObject|PyInit_|boost.*python' && return 0
      if ! deps="$(readelf -d "${usd_lib}" 2>&1)"; then
        echo "ERROR: readelf -d failed on ${usd_lib}: $(printf '%s' "${deps}" | sed -n '1p')" >&2
        exit 1
      fi
      has_match "${deps}" 'libX11|libGLX|libGL\.|libOpenGL|libvulkan|libpython' && return 0
      ;;
  esac
  return 1
}
if usd_needs_nopy; then
  USD_WORKDIR="${BAKU_USD_WORKDIR:-${SRC_ROOT}/usd-nopy-${PLATFORM_LIBS}}"
  USD_OVERLAY="${SRC_ROOT}/libdir-nopy-${PLATFORM_LIBS}"
  # One contract with tools/build-usd-nopy.sh, explicit for both entry points (this script and
  # tools/ci-build-lib.sh): the overlay dir, Blender's read-only lib dir and its USD patches.
  WORKDIR="${USD_WORKDIR}" LIBDIR_OVERLAY="${USD_OVERLAY}" BLENDER_LIBDIR="${LIBDIR}" \
    PATCHDIR="${BLENDER_DIR}/build_files/build_environment/patches" JOBS="${JOBS}" \
    bash "${REPO_ROOT}/tools/build-usd-nopy.sh"
  # The builder wrote the overlay the library links against. Resolve it for real and refuse to
  # run CMake unless the Python-free USD is actually there: a missing or stale overlay must not
  # fall through into a build against stock (Python-linked) USD.
  [ -d "${USD_OVERLAY}" ] || { echo "ERROR: build-usd-nopy.sh left no overlay dir ${USD_OVERLAY}" >&2; exit 1; }
  USD_OVERLAY="$(cd "${USD_OVERLAY}" && pwd -P)"
  if ! USD_TARGET="$(find "${USD_OVERLAY}/usd/lib" -maxdepth 1 -name 'libusd_ms.*' -print -quit 2>&1)"; then
    echo "ERROR: cannot list ${USD_OVERLAY}/usd/lib: $(printf '%s' "${USD_TARGET}" | sed -n '1p')" >&2
    exit 1
  fi
  [ -n "${USD_TARGET}" ] || { echo "ERROR: ${USD_OVERLAY}/usd/lib has no libusd_ms.*: the overlay does not point at the OpenUSD build" >&2; exit 1; }
  if [ ! -s "${USD_TARGET}" ] || ! is_binary "${USD_TARGET}"; then
    echo "ERROR: ${USD_TARGET} from the overlay is empty or not an ELF/Mach-O binary" >&2
    exit 1
  fi
  echo "USD overlay: ${USD_OVERLAY} (usd -> $(readlink "${USD_OVERLAY}/usd" 2>/dev/null || echo '?'))"
  LIBDIR="${USD_OVERLAY}"
fi

EXTRA_ARGS=()
if [ -n "${BLENDER_LIBDIR:-}" ] || [ "${LIBDIR}" != "${BLENDER_DIR}/lib/${PLATFORM_LIBS}" ]; then
  EXTRA_ARGS+=("-DLIBDIR=${LIBDIR}")
fi
if [ -n "${CCACHE:-}" ]; then
  EXTRA_ARGS+=("-DCMAKE_C_COMPILER_LAUNCHER=${CCACHE}" "-DCMAKE_CXX_COMPILER_LAUNCHER=${CCACHE}")
fi

if [ "${PLATFORM_LIBS}" = "linux_x64" ] && [ ! -d "${OPTIX_DIR}/.git" ]; then
  git clone --depth 1 --branch "${OPTIX_TAG}" https://github.com/NVIDIA/optix-dev.git "${OPTIX_DIR}"
fi
if [ "${PLATFORM_LIBS}" = "linux_x64" ] && [ "$(git -C "${OPTIX_DIR}" rev-parse HEAD)" != "${OPTIX_COMMIT}" ]; then
  echo "OptiX ${OPTIX_TAG} in ${OPTIX_DIR} is not the pinned ${OPTIX_COMMIT}" >&2
  exit 1
fi

# Apply our C ABI shim patch idempotently, judged by the patch itself and not by the existence of
# one header. A tree that has the shim but no longer reverses the current patch carries a
# different patch version (or unrelated edits), and silently computing a new hash over it would
# stamp the library with a patch it was not built from.
[ -f "${PATCH_FILE}" ] || { echo "No patch file ${PATCH_FILE}: set BAKU_PATCH to the patch the source tree carries" >&2; exit 1; }
# The Metal wavefront patch changes a GPU kernel signature and packed state. It is
# only for locally compiled Metal kernels, never the stock CUDA/OptiX/HIP archives.
# Feed git the whole series as one diff: reverse apply then unwinds the overlapping
# ShaderCache (#194) hunks in reverse order. Fingerprint the exact same bytes.
METAL_PATCH="${REPO_ROOT}/patches/blender-5.4-metal-m5.patch"
PATCH_SERIES=("$PATCH_FILE")
if [ "$PLATFORM_LIBS" = macos_arm64 ]; then
  case "${BAKU_METAL_M5:-1}" in
    1) PATCH_SERIES+=("$METAL_PATCH") ;;
    0) ;;
    *) echo "BAKU_METAL_M5 must be 0 or 1" >&2; exit 1 ;;
  esac
fi
if command -v sha256sum > /dev/null; then
  PATCH_SHA256="$(cat "${PATCH_SERIES[@]}" | sha256sum | cut -d ' ' -f 1)"
else
  PATCH_SHA256="$(cat "${PATCH_SERIES[@]}" | shasum -a 256 | cut -d ' ' -f 1)"
fi

apply_series() {
  cat "${PATCH_SERIES[@]}" | git -C "${BLENDER_DIR}" apply "$@" -
}

patch_state() {
  # Prints 0 when already applied and reversible, 1 when it applies cleanly to this tree, 2 when
  # neither (a different patch version or unrelated edits). The state is printed because
  # `case "$(patch_state)"` matches text, not the function's exit status.
  if apply_series --check --reverse > /dev/null 2>&1; then
    printf '0'
    return 0
  fi
  if apply_series --check > /dev/null 2>&1; then
    printf '1'
    return 0
  fi
  printf '2'
}

case "$(patch_state)" in
  0)
    echo "Patch series already applied (sha256 ${PATCH_SHA256}); verified by reverse apply."
    ;;
  1)
    apply_series
    if ! apply_series --check --reverse > /dev/null 2>&1; then
      echo "ERROR: applied ${PATCH_FILE} to ${BLENDER_DIR}, but it does not reverse-apply: the tree was changed under the patch" >&2
      exit 1
    fi
    echo "Applied patch series sha256 ${PATCH_SHA256}."
    ;;
  *)
    {
      echo "ERROR: ${PATCH_SERIES[*]} neither applies to nor reverse-applies from ${BLENDER_DIR}."
      echo "The tree carries a different patch version or unrelated edits to the files the patch"
      echo "touches; refusing to build and stamp a patch hash over it. Use a clean tree at"
      echo "${BLENDER_COMMIT} (for example: git -C ${BLENDER_DIR} reset --hard ${BLENDER_COMMIT} if"
      echo "it holds no work of yours), or point BLENDER_DIR at a clean worktree."
      echo "Files the tree reports as modified (first 10):"
      git -C "${BLENDER_DIR}" status --short | sed -n '1,10p'
    } >&2
    exit 1
    ;;
esac
[ -f "${BLENDER_DIR}/source/creator/ba_shim.h" ] || { echo "ERROR: ${BLENDER_DIR}/source/creator/ba_shim.h is missing after applying ${PATCH_FILE}" >&2; exit 1; }

cmake -S "${BLENDER_DIR}" -B "${BUILD_DIR}" -G Ninja \
  -C "${BLENDER_DIR}/build_files/cmake/config/blender_headless.cmake" \
  -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_INSTALL_PREFIX="${INSTALL_DIR}" \
  -DWITH_INSTALL_PORTABLE=ON \
  -DWITH_BAKU_LIB=ON \
  -DBAKU_LIB_PATCH="${PATCH_SHA256}" \
  -DWITH_HEADLESS=ON \
  -DWITH_CODEC_FFMPEG=ON \
  -DWITH_AUDASPACE=ON \
  -DWITH_CODEC_SNDFILE=ON \
  -DWITH_PYTHON=OFF \
  -DWITH_PYTHON_INSTALL=OFF \
  -DPYTHON_EXECUTABLE:FILEPATH="$build_python" \
  -DWITH_CYCLES=ON \
  -DWITH_MOD_FLUID=ON \
  -DWITH_FREESTYLE=ON \
  -DWITH_USD=ON \
  -DWITH_HYDRA=OFF \
  -DWITH_DRACO=OFF \
  -DWITH_MESHOPTIMIZER=OFF \
  -DWITH_KTX=ON \
  -DWITH_CYCLES_DEVICE_ONEAPI=OFF \
  -DWITH_XR_OPENXR=OFF \
  -DWITH_SDL=OFF \
  -DWITH_BLENDER_THUMBNAILER=OFF \
  -DWITH_DOC_MANPAGE=OFF \
  "${PLATFORM_ARGS[@]}" \
  ${EXTRA_ARGS[@]+"${EXTRA_ARGS[@]}"}

if [ -n "${BLENDER_CONFIGURE_ONLY:-}" ]; then
  exit 0
fi

ninja -C "${BUILD_DIR}" -j "${JOBS}" install

# OpenUSD's schema-codegen templates are for usdGenSchema, a Python tool this package does not
# ship: the plugin data the library needs does not include them. This is part of the install, not
# of the gate: the gate itself (including BAKU_SCAN_ONLY=1) only ever reads the install.
rm -rf "${INSTALL_DIR}/lib/usd/usd/resources/codegenTemplates"

no_python
# Cycles' precompiled CUDA/OptiX and HIP kernels (Linux), from the official Blender 5.4.0 alpha at
# PORTABLE_BLENDER_DIR (tools/fetch-cycles-kernels.sh fetches just them): this build makes none
# (WITH_CYCLES_{CUDA,HIP}_BINARIES=OFF); without them Cycles has no NVIDIA/AMD GPU, so missing ones fail.
if [ "${PLATFORM_LIBS}" = "linux_x64" ]; then
  KERNELS="${PORTABLE_BLENDER}/5.4/scripts/addons_core/cycles/lib"
  for pattern in 'kernel_sm_*.cubin.zst' 'kernel_compute_*.ptx.zst' 'kernel_optix*.ptx.zst' 'kernel_gfx*.fatbin.zst'; do
    if ! compgen -G "${KERNELS}/${pattern}" > /dev/null; then
      echo "No Cycles kernels ${pattern} in ${KERNELS}: set PORTABLE_BLENDER_DIR to Blender 5.4.0 alpha 19b49268ac05, or run tools/fetch-cycles-kernels.sh <dir> and set it to <dir>" >&2
      exit 1
    fi
  done
  mkdir -p "${INSTALL_DIR}/5.4/scripts/addons_core/cycles/lib"
  cp -f "${KERNELS}"/kernel_sm_*.cubin.zst "${KERNELS}"/kernel_compute_*.ptx.zst "${KERNELS}"/kernel_optix*.ptx.zst "${KERNELS}"/kernel_gfx*.fatbin.zst \
        "${INSTALL_DIR}/5.4/scripts/addons_core/cycles/lib/"
fi

echo "Installed ${LIB_FILE} -> ${INSTALL_DIR}/${LIB_FILE}"
ls -lh "${INSTALL_DIR}/${LIB_FILE}" "${INSTALL_DIR}/include/ba_shim.h"