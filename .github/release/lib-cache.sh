#!/usr/bin/env bash
# Each platform has its own current recipe on the release service. The service locates
# bytes; only the checked-in key and plan's exact filename can authorize a restore.
. "$(dirname "$0")/lib.sh"
release=$(cd "$(dirname "$0")" && pwd)
service=https://anoma.ly/release
case "$PLATFORM" in
  linux-x64 | darwin-arm64) ext=tar.zst ;;
  windows-x64) ext=tar.xz ;; # Git Bash includes xz.
  *) die "Unknown lib platform" ;;
esac
[[ "$LIB_RECIPE_KEY" =~ ^[0-9a-f]{64}$ ]] || die "Invalid lib recipe key"
file="libbaku-$PLATFORM-$LIB_RECIPE_KEY.$ext"

# Only the unprivileged builders call restore. It runs as a separate bash process so
# errexit and pipefail remain active when the workflow branches on its exit status.
restore() (
  local lib tmp base digest url openssl=openssl
  lib=$(posix "$BAKU_LIB_DIR")
  [ ! -e "$lib" ] && [ ! -L "$lib" ] || exit 1
  tmp=$(mktemp -d "$lib.tmp.XXXXXX")
  trap 'rm -rf "$tmp"' EXIT
  base="$service/$APP/libbaku/$PLATFORM"
  # The small latest links redirect to immutable /files/<sha256>/<name> objects.
  url=$(curl -fsSL --proto '=https' --connect-timeout 5 --max-time 15 --max-filesize 256 \
    -w '%{url_effective}' -o "$tmp/SHA256SUMS" "$base/sha256sums")
  digest=$(sha256 < "$tmp/SHA256SUMS" | cut -c1-64)
  [ "$url" = "$service/$APP/files/$digest/SHA256SUMS" ]
  curl -fsSL --proto '=https' --connect-timeout 5 --max-time 15 --max-filesize 64 \
    -o "$tmp/SHA256SUMS.sig" "$base/sha256sums-sig"
  [ "$(wc -c < "$tmp/SHA256SUMS.sig")" -eq 64 ]
  if command -v openssl3 > /dev/null; then openssl=openssl3; fi
  "$openssl" pkeyutl -verify -rawin -pubin -inkey "$release/signing.pub" \
    -in "$tmp/SHA256SUMS" -sigfile "$tmp/SHA256SUMS.sig"
  # Require one canonical line. Never interpret a downloaded manifest as a list of paths.
  digest=$(cut -c1-64 < "$tmp/SHA256SUMS")
  [[ "$digest" =~ ^[0-9a-f]{64}$ ]]
  printf '%s  %s\n' "$digest" "$file" | cmp - "$tmp/SHA256SUMS"
  curl -fsS --connect-timeout 5 --max-time 180 -o "$tmp/$file" "$service/$APP/files/$digest/$file"
  [ "$(sha256 < "$tmp/$file" | cut -c1-64)" = "$digest" ]
  mkdir "$tmp/lib"
  if [ "$ext" = tar.zst ]; then
    zstd -dcq "$tmp/$file" | tar -xf - -C "$tmp/lib"
    BAKU_SCAN_ONLY=1 BAKU_LIB_DIR="$tmp/lib" tools/build-blender.sh
  else
    tar -xJf "$tmp/$file" -C "$tmp/lib"
    BAKU_SCAN_ONLY=1 BAKU_LIB_DIR="$(cygpath -w "$tmp/lib")" pwsh -NoProfile -File tools/build-blender.ps1
  fi
  mv "$tmp/lib" "$lib"
)

case "$1" in
  restore) restore ;;
  pack)
    lib=$(posix "$BAKU_LIB_DIR")
    out=$(posix "$2")
    mkdir -p "$out"
    if [ "$ext" = tar.zst ]; then
      COPYFILE_DISABLE=1 tar -C "$lib" -cf - . | zstd -q -T4 -3 -o "$out/$file"
    else
      XZ_OPT='-1 -T4' tar -C "$lib" -cJf "$out/$file" .
    fi
    ;;
  prepare)
    # After verify-artifacts.sh, before credentials. Bind the one permitted payload
    # to the recipe from plan, never sign a general-purpose build-supplied manifest.
    src=$2
    out=$3
    [ -f "$src/$file" ] && [ ! -L "$src/$file" ] || die "Missing $file"
    mkdir "$out"
    cp "$src/$file" "$out/"
    digest=$(sha256 < "$out/$file" | cut -c1-64)
    printf '%s  %s\n' "$digest" "$file" > "$out/SHA256SUMS"
    # Git Bash writes the binary marker " *" instead of "  ". Sign one portable form.
    sed 's/ [*]/  /' "$src/SHA256SUMS" | cmp - "$out/SHA256SUMS" || die "Unexpected lib manifest"
    ;;
  publish)
    case "$CHANNEL" in dev | stable) ;; *) die "Not a publishing channel" ;; esac
    out=$2
    jq -n --arg channel "$PLATFORM" --arg version "$RELEASE_VERSION" \
      '{channel: $channel, version: $version, distributions: [{kind: "direct"}]}' > "$out/release.json"
    RELEASE=$service bash "$release/release-client.sh" publish --app "$APP" --artifact libbaku \
      --release "$out/release.json" --verify-downloads --target "$PLATFORM=$out/$file" \
      --target "sha256sums=$out/SHA256SUMS" --target "sha256sums-sig=$out/SHA256SUMS.sig"
    ;;
  *) die "Expected restore, pack, prepare or publish" ;;
esac
