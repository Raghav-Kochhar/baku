#!/usr/bin/env bash
# sign-macos.sh <build dir> <out dir>: signs the macOS archive tools/release-build.sh built (its
# code signed ad hoc by the linker) with the Developer ID, hardened runtime and a secure
# timestamp, notarizes it, and writes the same archive, signed, into <out dir> (Darkline's and
# Hex's sign-macos.sh, for a prefix of executables and libraries instead of an app):
#
#   baku-<version>-darwin-arm64.tar.xz   bin/ba (anomaly.baku.cli), bin/ba-daemon
#                                        (anomaly.baku.daemon, entitlements.plist), and
#                                        every Mach-O library under lib/; notarized, not stapled (bare
#                                        Mach-O files cannot hold a ticket; Gatekeeper finds the
#                                        ticket online, and curl downloads carry no quarantine)
#
# Everything here is data: nothing from the build is ever run.
#
# Environment: RELEASE_VERSION, RELEASE_SIGNING_IDENTITY, RELEASE_KEYCHAIN, RELEASE_NOTARY_KEY
# (macos-credentials.sh), RELEASE_NOTARY_KEY_ID, RELEASE_NOTARY_ISSUER.
. "$(dirname "$0")/lib.sh"

build=$(cd "$1" && pwd)
out=$2
release=$(cd "$(dirname "$0")" && pwd)
archive=$(archive darwin-arm64)
prefix=${archive%.tar.xz}
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$out"

[ -f "$build/$archive" ] || die "The macOS build has no $archive."
tar -xJf "$build/$archive" -C "$work"
root="$work/$prefix"
[ "$(cd "$work" && ls)" = "$prefix" ] || die "$archive must hold exactly $prefix/."
[ -f "$root/bin/$CLI" ] && [ -f "$root/bin/$CLI-daemon" ] || die "$archive lacks bin/$CLI or bin/$CLI-daemon."

sign() {
  codesign --force --timestamp --options runtime --keychain "$RELEASE_KEYCHAIN" --sign "$RELEASE_SIGNING_IDENTITY" "$@"
}

# Every Mach-O file: thin arm64, inside bin/ or lib/. Only the two in bin/ may be executables.
(cd "$root" && find . -type f -print0 | xargs -0 file | sed -n 's|^\./\([^:]*\): *Mach-O.*|\1|p' | LC_ALL=C sort) > "$work/macho"
[ -s "$work/macho" ] || die "$archive holds no Mach-O files."
while IFS= read -r file; do
  case "$file" in bin/"$CLI" | bin/"$CLI-daemon" | lib/*) ;; *) die "Unexpected code in $archive: $file" ;; esac
  [ "$(lipo -archs "$root/$file")" = arm64 ] || die "$file is not a thin arm64 Mach-O."
  if [ "${file#lib/}" = "$file" ]; then continue; fi
  case "$(file -b "$root/$file")" in
    *executable*) die "Unexpected executable in lib/: $file" ;;
  esac
done < "$work/macho"
echo "Signing $(wc -l < "$work/macho" | tr -d ' ') Mach-O files."

# Libraries first, then the executables that load them.
grep '^lib/' "$work/macho" | while IFS= read -r file; do sign "$root/$file" > /dev/null; done
sign --identifier "$ID.daemon" --entitlements "$release/entitlements.plist" "$root/bin/$CLI-daemon"
sign --identifier "$ID.cli" "$root/bin/$CLI"
while IFS= read -r file; do
  codesign --verify --strict "$root/$file" || die "$file does not verify."
done < "$work/macho"

/usr/bin/ditto -c -k --sequesterRsrc --keepParent "$root" "$work/notarize.zip"
result="$work/notary.json"
xcrun notarytool submit "$work/notarize.zip" --key "$RELEASE_NOTARY_KEY" --key-id "$RELEASE_NOTARY_KEY_ID" \
  --issuer "$RELEASE_NOTARY_ISSUER" --wait --timeout 45m --output-format json > "$result" || true
if [ "$(jq -r '.status // empty' "$result")" != Accepted ]; then
  cat "$result" >&2
  id=$(jq -r '.id // empty' "$result")
  [ -z "$id" ] || xcrun notarytool log "$id" --key "$RELEASE_NOTARY_KEY" --key-id "$RELEASE_NOTARY_KEY_ID" \
    --issuer "$RELEASE_NOTARY_ISSUER" >&2 || true
  die "Notarization of $archive was not accepted."
fi
echo "Notarized $archive ($(jq -r .id "$result"))."

COPYFILE_DISABLE=1 tar -C "$work" --uid 0 --gid 0 --options xz:compression-level=9,xz:threads=0 -cJf "$out/$archive" "$prefix"
ls -l "$out"