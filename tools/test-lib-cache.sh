#!/usr/bin/env bash
# Offline release-cache contract. Needs OpenSSL 3, zstd and the Ubuntu plan tools.
set -euo pipefail
cd "$(dirname "$0")/.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/.github/workflows" "$tmp/crates/ba-edit/src/codec" "$tmp/bin"
cp -R .github/release "$tmp/.github/"
cp .github/workflows/release.yml "$tmp/.github/workflows/"
cp -R patches tools "$tmp/"
cp crates/ba-edit/src/codec/sys.rs "$tmp/crates/ba-edit/src/codec/"
cd "$tmp"
r=.github/release
key() { bash "$r/lib-recipe-key.sh" "$1"; }
export PLATFORM=linux-x64
LIB_RECIPE_KEY=$(key "$PLATFORM")
export LIB_RECIPE_KEY
[[ "$LIB_RECIPE_KEY" =~ ^[0-9a-f]{64}$ ]]
[ "$LIB_RECIPE_KEY" = "$(key "$PLATFORM")" ]
for platform in darwin-arm64 windows-x64; do
  other=$(key "$platform")
  [ "$other" != "$LIB_RECIPE_KEY" ]
done
for input in patches/blender-5.3-ba-lib.patch tools/build-blender.sh tools/build-blender.ps1 \
  tools/build-usd-nopy.sh tools/build-usd-nopy.ps1 tools/fetch-cycles-kernels.sh tools/ci-build-lib.sh \
  tools/msvc.ps1 tools/build-edit-codecs.sh crates/ba-edit/src/codec/sys.rs .github/workflows/release.yml; do
  cp "$input" original
  printf x >> "$input"
  changed=$(key "$PLATFORM")
  [ "$changed" != "$LIB_RECIPE_KEY" ] || { echo "Key ignores $input"; exit 1; }
  mv original "$input"
done
echo "PASS deterministic recipe, platform separation and one-byte changes"

# Stand in for the network and ABI scanner. Exercise the real archive, artifact
# hand-off, signing and verification scripts with a throwaway key in the copy.
mkdir -p source/lib
echo native > source/libbaku.so
echo usd > source/lib/usd.so
ln -s usd.so source/lib/link
export BAKU_LIB_DIR="$tmp/restored"
cache() { bash "$r/lib-cache.sh" "$@"; }
name="libbaku-$PLATFORM"
BAKU_LIB_DIR="$tmp/source" cache pack "in/$name"
digest=$(bash "$r/write-checksums.sh" "in/$name")
RELEASE_DIGESTS="$name=$digest" bash "$r/verify-artifacts.sh" in
cache prepare "in/$name" dist
# A Windows upload carries the sha256sum binary marker. Linux signs the canonical form.
sed 's/  / */' "in/$name/SHA256SUMS" > windows-sums
cp windows-sums "in/$name/SHA256SUMS"
cache prepare "in/$name" portable
cmp dist/SHA256SUMS portable/SHA256SUMS
cp dist/SHA256SUMS "in/$name/SHA256SUMS"
openssl genpkey -algorithm ED25519 -out key.pem
openssl pkey -in key.pem -pubout -out "$r/signing.pub"
RELEASE_SIGNING_KEY=$(cat key.pem) bash "$r/sign-checksums.sh" dist
echo 'touch published' > "$r/release-client.sh"
if CHANNEL=check RELEASE_VERSION=0.0.0-dev-1 cache publish dist 2>/dev/null; then exit 1; fi
[ ! -e published ]

cat > bin/curl <<'CURL'
#!/usr/bin/env bash
set -eu
while [ "$1" != -o ]; do shift; done
case "$3" in
  */sha256sums)
    cp dist/SHA256SUMS "$2"
    printf 'https://anoma.ly/release/baku/files/%s/SHA256SUMS' "$(sha256sum < "$2" | cut -c1-64)" ;;
  */sha256sums-sig) cp dist/SHA256SUMS.sig "$2" ;;
  */files/*) touch fetched; cp dist/*.tar.zst "$2" ;;
  *) exit 1 ;;
esac
CURL
cat > tools/build-blender.sh <<'SCAN'
#!/usr/bin/env bash
[ "$BAKU_SCAN_ONLY" = 1 ] && [ -s "$BAKU_LIB_DIR/libbaku.so" ] && [ ! -f fail-scan ]
SCAN
cat > bin/tar <<'TAR'
#!/usr/bin/env bash
touch unpacked
exec "$REAL_TAR" "$@"
TAR
chmod +x bin/* tools/build-blender.sh
REAL_TAR=$(command -v tar)
export REAL_TAR PATH="$tmp/bin:$PATH"
cache restore
diff -r source restored
[ -L restored/lib/link ]
[ -f unpacked ]
rm -rf restored unpacked fetched
echo "PASS signed roundtrip, symlink and check publication guard"

reject() {
  if cache restore >log 2>&1; then echo "Accepted $1"; exit 1; fi
  [ ! -e restored ] && [ ! -e unpacked ] || { echo "Unpacked $1"; exit 1; }
  echo "PASS rejected $1 before unpack"
}
mv dist/SHA256SUMS manifest
reject "missing manifest"
mv manifest dist/SHA256SUMS
archive="dist/$name-$LIB_RECIPE_KEY.tar.zst"
cp "$archive" original
printf x | dd of="$archive" bs=1 count=1 conv=notrunc 2>/dev/null
reject "one-byte archive tamper"
[ -f fetched ]
rm fetched
cp "$archive" "in/$name/"
if RELEASE_DIGESTS="$name=$digest" bash "$r/verify-artifacts.sh" in >/dev/null 2>&1; then
  echo "Accepted replaced build artifact"; exit 1
fi
mv original "$archive"
mv dist/SHA256SUMS.sig trusted
openssl genpkey -algorithm ED25519 -out other.pem
openssl pkeyutl -sign -rawin -inkey other.pem -in dist/SHA256SUMS -out dist/SHA256SUMS.sig
reject "different signing key"
mv trusted dist/SHA256SUMS.sig
LIB_RECIPE_KEY=$other reject "valid signature for a different recipe"
PLATFORM=darwin-arm64 reject "valid signature for a different platform"
cp dist/SHA256SUMS manifest
cp dist/SHA256SUMS.sig trusted
cat manifest >> dist/SHA256SUMS
openssl pkeyutl -sign -rawin -inkey key.pem -in dist/SHA256SUMS -out dist/SHA256SUMS.sig
reject "valid signature over duplicate entries"
mv manifest dist/SHA256SUMS
mv trusted dist/SHA256SUMS.sig
[ ! -e fetched ]
touch fail-scan
if cache restore >log 2>&1; then exit 1; fi
[ -f unpacked ] && [ ! -e restored ] || exit 1
echo "PASS failed scan leaves no partial installation"
