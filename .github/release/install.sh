#!/bin/sh
# Installs @NAME@ (@CLI@ and the Blender library it drives) from Anomaly's release service.
#
#   curl -fsSL @SERVICE@/cli/stable/install | sh
#   curl -fsSL @SERVICE@/cli/stable/install | sh -s -- uninstall
#
# (cli/dev/install until there is a stable release.)
#
# BAKU_CHANNEL        stable or dev (the newest dev build); unset, stable, or dev while there is no
#                     stable release yet
# BAKU_INSTALL_VERSION a stable version to install instead, from its GitHub release (or
#                     sh -s -- --version <version>)
# BAKU_PREFIX         where @NAME@ goes: default ${XDG_DATA_HOME:-~/.local/share}/@APP@, holding
#                     versions/<version>/ (bin/, lib/, skills/), current -> versions/<version>
#                     and install.json, the receipt an update reads
# BAKU_INSTALL        directory for the @CLI@ link: default ~/.local/bin
# BAKU_RELEASE_URL    a URL (https://, http:// or file://) of a directory holding a release's files
#                     and SHA256SUMS, instead of the release service: a mirror, a local build, or a
#                     GitHub release fetched with `gh release download`
#
# Every download must match the release's SHA256SUMS, and SHA256SUMS must carry the release key's
# ed25519 signature, checked with OpenSSL 3 (SHA256SUMS.sig; openssl, or openssl3 as EPEL installs
# it on RHEL 8) or, where there's none (stock macOS has LibreSSL), with ssh-keygen -Y verify from
# OpenSSH 8.1 or later (SHA256SUMS.sshsig). Without either, nothing is installed.
#
# An update unpacks the new version beside the running one and swaps current to it in one rename,
# so a daemon still running the previous version keeps its files: the previous version stays until
# the next install, which removes it.
# Linux x64 with glibc 2.28 or newer, zstd to unpack it, and the X11 and OpenGL client libraries
# stock Blender needs too (libX11, libXext, libSM, libICE, libGL), or macOS on Apple silicon. GPU
# rendering needs the NVIDIA driver (Cycles CUDA/OptiX, EEVEE on Vulkan) on Linux; Metal on macOS.
set -eu

name="@NAME@"
app="@APP@"
id="@ID@"
cli="@CLI@"
repo="@REPO@"
service="@SERVICE@"
signing_key="@SIGNING_KEY@"
ssh_key="@SSH_KEY@"

fail() {
  echo "$cli: $*" >&2
  exit 1
}

case "$(uname -s)-$(uname -m)" in
  Linux-x86_64 | Linux-amd64) platform="linux-x64" ext="tar.zst" ;;
  Darwin-arm64) platform="darwin-arm64" ext="tar.xz" ;;
  *) fail "no $name build for $(uname -s) $(uname -m); there are builds for Linux x64 and macOS on Apple silicon" ;;
esac

prefix="${BAKU_PREFIX:-${XDG_DATA_HOME:-$HOME/.local/share}/$app}"
prefix="${prefix%/}"
dir="${BAKU_INSTALL:-$HOME/.local/bin}"
# ours <dir>: whether <dir> is a prefix this script installed (its receipt, install.json).
ours() {
  { [ -f "$1/install.json" ] && grep -q "\"app\":\"$app\"" "$1/install.json"; } ||
    [ "$(ls -A "$1" 2>/dev/null)" = versions ] # an install that stopped before its receipt
}

uninstall() {
  # Links this script made: to current/ now, to the prefix itself before versioned installs.
  for file in "$cli" "$cli-daemon"; do
    if [ -L "$dir/$file" ]; then
      case "$(readlink "$dir/$file")" in
        "$prefix/current/bin/$file" | "$prefix/bin/$file")
          rm -f "$dir/$file"
          echo "Removed $dir/$file"
          ;;
      esac
    fi
  done
  if ours "$prefix"; then
    rm -rf "$prefix"
    echo "Removed $prefix"
  fi
  echo "Settings, sessions and caches stay in ~/.config/$app, ~/.local/state/$app and ~/.$app."
}

action=install
install_version="${BAKU_INSTALL_VERSION:-}"
usage="usage: install.sh [install|uninstall] [--version <version>]"
while [ $# -gt 0 ]; do
  case "$1" in
    install | uninstall) action="$1" ;;
    --version) [ $# -gt 1 ] || fail "$usage"; install_version="$2"; shift ;;
    --version=*) install_version="${1#--version=}" ;;
    *) fail "$usage" ;;
  esac
  shift
done
if [ "$action" = uninstall ]; then
  uninstall
  exit 0
fi
[ -n "$signing_key" ] || fail "this install script carries no release key, so it can't verify a release"

if [ "$platform" = linux-x64 ]; then
  glibc="$(ldd --version 2>/dev/null | head -n 1 | sed -n 's/.* \([0-9][0-9]*\)\.\([0-9][0-9]*\)$/\1 \2/p')"
  # shellcheck disable=SC2086 # two numbers, split on purpose
  [ -n "$glibc" ] && set -- $glibc && { [ "$1" -gt 2 ] || { [ "$1" -eq 2 ] && [ "$2" -ge 28 ]; }; } ||
    fail "$name needs glibc 2.28 or newer (RHEL 8, Debian 10, Ubuntu 18.10 and later)"
  command -v zstd >/dev/null 2>&1 || fail "zstd is required to unpack $name (apt install zstd, dnf install zstd)"
fi
command -v curl >/dev/null 2>&1 || fail "curl is required"
if command -v sha256sum >/dev/null 2>&1; then
  sha256() { sha256sum "$1" | cut -d ' ' -f 1; }
elif command -v shasum >/dev/null 2>&1; then
  sha256() { shasum -a 256 "$1" | cut -d ' ' -f 1; }
else
  fail "sha256sum or shasum is required to verify the download"
fi
if [ -e "$prefix" ] && ! ours "$prefix"; then
  fail "$prefix exists and is not a $name install; remove it, or set BAKU_PREFIX to another directory"
fi

mkdir -p "$prefix/versions"
# Unpacked beside the versions, so putting one in place is a rename on one filesystem.
tmp="$(mktemp -d "$prefix/versions/.install.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT

# A file comes from $base/<name> (BAKU_RELEASE_URL or a GitHub release), else from the release
# service, which keeps every file at $service/files/<sha256>/<name>: the channel's manifest names
# SHA256SUMS and its signatures, and SHA256SUMS names the rest.
base=""
if [ -n "${BAKU_RELEASE_URL:-}" ]; then
  base="${BAKU_RELEASE_URL%/}"
  channel="${BAKU_CHANNEL:-local}"
elif [ -n "$install_version" ]; then
  # It goes into a URL, so it must be a SemVer version, v?X.Y.Z[-prerelease], and nothing that
  # could point the download elsewhere (no /, .., % or newline).
  semver="${install_version#v}"
  core="${semver%%-*}"
  pre=""
  [ "$core" = "$semver" ] || pre="${semver#*-}"
  bad_version() { fail "--version must be a version like 1.2.3 or 1.2.3-beta.1, not '$install_version'"; }
  case "$core" in "" | *[!0-9.]* | .* | *. | *..*) bad_version ;; esac
  [ "$(printf '%s' "$core" | tr -cd . | wc -c | tr -d ' ')" = 2 ] || bad_version
  if [ "$core" != "$semver" ]; then
    case "$pre" in "" | *[!0-9A-Za-z.-]* | *..*) bad_version ;; esac
  fi
  channel="stable"
  base="https://github.com/$repo/releases/download/v${install_version#v}"
else
  channel="${BAKU_CHANNEL:-}"
  case "$channel" in
    "" | stable | dev) ;;
    *) fail "BAKU_CHANNEL must be stable or dev, not $channel" ;;
  esac
  if [ "$channel" != dev ]; then
    status="$(curl -sSL -o "$tmp/manifest.json" -w '%{http_code}' "$service/cli/stable.json" 2>/dev/null || true)"
    case "$status" in
      200) channel="stable" ;;
      404)
        [ "$channel" != stable ] || fail "no stable release at $service yet"
        echo "$name has no stable release yet; installing the newest dev build (BAKU_CHANNEL=stable requires stable)." >&2
        channel="dev"
        ;;
      *) fail "could not read $service/cli/stable.json (HTTP ${status:-none})" ;;
    esac
  fi
  if [ "$channel" = dev ]; then
    curl -fsSL -o "$tmp/manifest.json" "$service/cli/dev.json" || fail "could not read $service/cli/dev.json"
  fi
fi
where="${base:-$service/cli/$channel.json}"

# fetch <name> <target>: SHA256SUMS or a signature of it into $tmp, from $base or as the manifest's
# <target> (its url is a path on the service's host; JSON read without jq, which few systems have).
fetch() {
  if [ -n "$base" ]; then
    curl -fsSL -o "$tmp/$1" "$base/$1"
  else
    url="$(tr -d ' \t\r\n' < "$tmp/manifest.json" | grep -o "\"$2\":{[^}]*}" | grep -o '"url":"/[^"]*"' | sed 's/^"url":"//; s/"$//')"
    [ -n "$url" ] && curl -fsSL -o "$tmp/$1" "${service%%/release/*}$url"
  fi
}

fetch SHA256SUMS sha256sums || fail "no SHA256SUMS at $where"
verified=""
# OpenSSL 3 checks ed25519 (pkeyutl -rawin); RHEL 8 ships 1.1.1 as openssl and OpenSSL 3 from EPEL
# as openssl3, so either name will do.
ossl=""
for candidate in openssl openssl3; do
  if command -v "$candidate" >/dev/null 2>&1 && "$candidate" pkeyutl -help 2>&1 | grep -q -- '-rawin'; then
    ossl="$candidate"
    break
  fi
done
if [ -n "$ossl" ]; then
  fetch SHA256SUMS.sig sha256sums-sig || fail "the release at $where is not signed (no SHA256SUMS.sig)"
  printf -- '-----BEGIN PUBLIC KEY-----\n%s\n-----END PUBLIC KEY-----\n' "$signing_key" > "$tmp/release.pub"
  "$ossl" pkeyutl -verify -pubin -inkey "$tmp/release.pub" -rawin -in "$tmp/SHA256SUMS" -sigfile "$tmp/SHA256SUMS.sig" >/dev/null 2>&1 ||
    fail "SHA256SUMS does not carry the release key's signature; refusing to install"
  verified="$ossl"
# OpenSSH before 8.1 has no -Y, and says so; any other failure is the signature's.
elif [ -n "$ssh_key" ] && command -v ssh-keygen >/dev/null 2>&1 && ! ssh-keygen -Y verify </dev/null 2>&1 | grep -qi -e 'illegal option' -e 'unknown option' -e 'unsupported operation'; then
  fetch SHA256SUMS.sshsig sha256sums-sshsig || fail "the release at $where has no signature ssh-keygen reads (no SHA256SUMS.sshsig)"
  printf 'release namespaces="%s" ssh-ed25519 %s\n' "$id" "$ssh_key" > "$tmp/signers"
  ssh-keygen -Y verify -f "$tmp/signers" -I release -n "$id" -s "$tmp/SHA256SUMS.sshsig" < "$tmp/SHA256SUMS" >/dev/null 2>&1 ||
    fail "SHA256SUMS does not carry the release key's signature; refusing to install"
  verified="ssh-keygen"
else
  fail "can't check the release's signature: that needs OpenSSL 3 or ssh-keygen from OpenSSH 8.1 or later, and this system has $( (openssl version || echo "no openssl") 2>/dev/null | head -n 1) and no ssh-keygen with -Y verify.
On RHEL 8, Rocky 8 or Alma 8: dnf install epel-release && dnf install openssl3, then run this again"
fi
echo "Verified the release's signature ($verified)."

archive="$(awk -v re="^$app-.+-$platform\\\\.$ext\$" '$2 ~ re { print $2; exit }' "$tmp/SHA256SUMS")"
[ -n "$archive" ] || fail "the release at $where has no $platform build"
version="${archive#"$app-"}"
version="${version%"-$platform.$ext"}"
# It names a folder: a version's characters only.
case "$version" in "" | .* | *[!0-9A-Za-z.-]* | *..*) fail "the release at $where has an unexpected version '$version'" ;; esac
expected="$(awk -v f="$archive" '$2 == f { print $1 }' "$tmp/SHA256SUMS")"
if [ "$(readlink "$prefix/current" 2>/dev/null)" = "versions/$version" ] && [ -x "$prefix/versions/$version/bin/$cli" ]; then
  echo "$name $version is already installed and current."
  exit 0
fi
url="${base:-$service/files/$expected}/$archive"
echo "Downloading $name $version ($channel) for $platform..."
curl -fSL --progress-bar -o "$tmp/$archive" "$url" || fail "could not download $url"
actual="$(sha256 "$tmp/$archive")"
[ "$expected" = "$actual" ] || fail "checksum mismatch for $archive (expected $expected, got $actual)"

mkdir "$tmp/unpacked"
if [ "$ext" = tar.zst ]; then
  zstd -dcq "$tmp/$archive" | tar -xf - -C "$tmp/unpacked"
else
  tar -xJf "$tmp/$archive" -C "$tmp/unpacked"
fi
rm -f "$tmp/$archive"
new="$tmp/unpacked/$app-$version-$platform"
[ -x "$new/bin/$cli" ] && [ -x "$new/bin/$cli-daemon" ] && [ -d "$new/lib" ] || fail "$archive is not a $name $platform build"

# Like stock Blender, the library needs the system's X11 and OpenGL client libraries (USD links
# them), even headless; desktops have them, minimal containers don't.
if [ "$platform" = linux-x64 ] && command -v ldd >/dev/null 2>&1; then
  missing="$(ldd "$new/bin/$cli-daemon" 2>/dev/null | awk '/not found/ { print $1 }' | sort -u | tr '\n' ' ')"
  [ -z "$missing" ] || fail "$name needs system libraries this system lacks: $missing
Install them, then run this again:
  Debian, Ubuntu:        apt install libx11-6 libxext6 libsm6 libice6 libgl1
  Fedora, RHEL, Rocky:   dnf install libX11 libXext libSM libICE libglvnd-glx"
fi

# The receipt: only an install from a channel updates itself; one from elsewhere (BAKU_RELEASE_URL
# without BAKU_CHANNEL) has none.
root="$(cd "$prefix" && pwd -P)"
escaped="$(printf '%s' "$root" | sed 's/[\\"]/\\&/g')"
case "$channel" in
  stable | dev) printf '{"app":"%s","artifact":"cli","channel":"%s","method":"direct","root":"%s"}\n' "$app" "$channel" "$escaped" > "$tmp/install.json" ;;
  *) printf '{"app":"%s","artifact":"cli","method":"direct","root":"%s"}\n' "$app" "$escaped" > "$tmp/install.json" ;;
esac

# An install from before versioned folders (bin/ and lib/ in the prefix itself) becomes the
# previous version, kept until the next install like any other.
previous=""
if [ -d "$prefix/bin" ] && [ ! -L "$prefix/current" ]; then
  previous="flat"
  mkdir "$prefix/versions/$previous"
  for entry in bin lib skills LICENSE; do
    [ ! -e "$prefix/$entry" ] || mv "$prefix/$entry" "$prefix/versions/$previous/"
  done
elif [ -L "$prefix/current" ]; then
  previous="$(readlink "$prefix/current")"
  previous="${previous#versions/}"
fi

# A leftover copy of this version that isn't current (a failed or older install) is replaced.
rm -rf "$prefix/versions/$version"
mv "$new" "$prefix/versions/$version"
# current moves in one rename, so it always names a whole version.
ln -s "versions/$version" "$tmp/current"
case "$platform" in
  linux-*) mv -T "$tmp/current" "$prefix/current" ;;
  darwin-*) mv -h "$tmp/current" "$prefix/current" ;;
esac
mv -f "$tmp/install.json" "$prefix/install.json"

# Keep the current version and the one before it, which a daemon may still be running.
for old in "$prefix"/versions/* "$prefix"/versions/.[!.]*; do
  [ -e "$old" ] || continue
  case "$(basename "$old")" in
    "$version" | "$previous" | "$(basename "$tmp")") ;;
    *) rm -rf "$old" ;;
  esac
done

mkdir -p "$dir"
if [ -e "$dir/$cli" ] && [ ! -L "$dir/$cli" ]; then
  fail "$dir/$cli exists and is not a link; remove it, or set BAKU_INSTALL to another directory"
fi
ln -sfn "$prefix/current/bin/$cli" "$dir/$cli"
# The ba-daemon link earlier installs made; ba finds ba-daemon beside its own path.
if [ -L "$dir/$cli-daemon" ] && [ "$(readlink "$dir/$cli-daemon")" = "$prefix/bin/$cli-daemon" ]; then
  rm -f "$dir/$cli-daemon"
fi

echo "Installed $("$prefix/current/bin/$cli" --version) to $prefix/versions/$version, linked from $dir/$cli"
if [ -d "$prefix/current/skills/baku" ]; then
  echo "Bundled baku skill: $prefix/current/skills/baku"
  echo "Copy or symlink it to ~/.config/opencode/skills/baku or ~/.claude/skills/baku, then run $cli guide."
fi
case ":$PATH:" in
  *":$dir:"*) ;;
  *) echo "Add $dir to your PATH to run $cli, for example:"
     echo "  export PATH=\"$dir:\$PATH\"" ;;
esac
if [ -n "$previous" ] && [ "$previous" != "$version" ]; then
  echo "A session already running keeps $previous until: $cli session.save, then $cli session.shutdown."
fi
