#!/bin/sh
# Downloads OpenTUI's native library into vendor/opentui-native. Needs curl and unzip.
# Takes another platform to build for, such as Darwin-x86_64.
set -eu

# Keep in step with the opentui version in Cargo.toml. The checksums are on the release page.
VERSION=0.9.19
target="${1:-$(uname -s)-$(uname -m)}"
case "$target" in
  Darwin-arm64) platform=darwin-arm64 sum=101f670350c17bce1d6c286feb1ea6cc3ca537527bb0673b08755f272bebdf7b ;;
  Darwin-x86_64) platform=darwin-x64 sum=5fccf3c7533cab4bf767ec4e581bac7a16d69668a495115737998c6212fc92eb ;;
  Linux-aarch64) platform=linux-arm64 sum=947a01c6e9766e9754fffa0b200dac11f1f0646919c6c03aa0dd65d329c238d4 ;;
  Linux-x86_64) platform=linux-x64 sum=0605fc5730ecfbd6a115ae339e1a149c03f6f65df0e3b47304d502f3110d90f3 ;;
  *) echo "No OpenTUI build for $target" >&2; exit 1 ;;
esac

dir="$(cd "$(dirname "$0")/.." && pwd)/vendor/opentui-native"
zip="$(mktemp)"
trap 'rm -f "$zip"' EXIT
curl -fL --progress-bar -o "$zip" \
  "https://github.com/anomalyco/opentui/releases/download/v$VERSION/opentui-native-v$VERSION-$platform.zip"
if command -v sha256sum >/dev/null; then actual="$(sha256sum "$zip")"; else actual="$(shasum -a 256 "$zip")"; fi
if [ "${actual%% *}" != "$sum" ]; then
  echo "The download does not match its checksum. Nothing was installed." >&2
  exit 1
fi
rm -rf "$dir"
mkdir -p "$dir"
unzip -q "$zip" -d "$dir"
echo "OpenTUI $VERSION ($platform) is in vendor/opentui-native"
