#!/bin/sh
# Builds httpick for a Rust target and packs it, with all licenses, into dist. Needs cargo, curl, and jq.
# Run scripts/fetch-opentui.sh for the same platform first.
set -eu
cd "$(dirname "$0")/.."

target="$1"
case "$target" in
  aarch64-apple-darwin) platform=darwin_arm64 ;;
  x86_64-apple-darwin) platform=darwin_amd64 ;;
  aarch64-unknown-linux-gnu) platform=linux_arm64 ;;
  x86_64-unknown-linux-gnu) platform=linux_amd64 ;;
  *) echo "Unknown target $target" >&2; exit 1 ;;
esac

cargo build --locked --release --target "$target"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/licenses/opentui-native" dist
cp "target/$target/release/httpick" LICENSE README.md "$work"
cp vendor/opentui-native/*LICENSE* vendor/opentui-native/AUTHORS* vendor/opentui-native/PATENTS* \
  vendor/opentui-native/FFMPEG-SOURCE.md "$work/licenses/opentui-native"

cargo metadata --locked --format-version 1 --filter-platform "$target" > "$work/metadata.json"
jq -r '.packages[] | select(.source) | [.name, .version, .repository, .manifest_path] | @tsv' "$work/metadata.json" \
  > "$work/crates.tsv"
while IFS="$(printf '\t')" read -r name version repository manifest; do
  to="$work/licenses/$name"
  mkdir -p "$to"
  find "$(dirname "$manifest")" -maxdepth 1 -type f \( -iname 'LICEN[SC]E*' -o -iname 'COPYING*' -o -iname 'NOTICE*' \
    -o -iname 'UNLICENSE*' \) -exec cp {} "$to" \;
  # Some crates leave their license out of the package.
  [ -n "$(ls "$to")" ] || curl -fsSL --retry 3 -o "$to/LICENSE" "$repository/raw/v$version/LICENSE"
done < "$work/crates.tsv"

version="$(jq -r '.packages[] | select(.name == "httpick") | .version' "$work/metadata.json")"
tar -czf "dist/httpick_${version}_$platform.tar.gz" -C "$work" httpick LICENSE README.md licenses
echo "dist/httpick_${version}_$platform.tar.gz"
