#!/bin/sh
# Prints the Homebrew formula for a version whose four archives are in dist.
set -eu
cd "$(dirname "$0")/../dist"

version="$1"
source_of() {
  file="httpick_${version}_$1.tar.gz"
  if command -v sha256sum >/dev/null; then sum="$(sha256sum "$file")"; else sum="$(shasum -a 256 "$file")"; fi
  echo "      url \"https://github.com/chriha/httpick/releases/download/v$version/$file\""
  echo "      sha256 \"${sum%% *}\""
}
# Not inside of the text below, where a missing file would go unnoticed.
darwin_arm64="$(source_of darwin_arm64)"
darwin_amd64="$(source_of darwin_amd64)"
linux_arm64="$(source_of linux_arm64)"
linux_amd64="$(source_of linux_amd64)"

cat <<EOF
# typed: strict
# frozen_string_literal: true

# Written by scripts/formula.sh in chriha/httpick. Changes here are lost with the next release.
class Httpick < Formula
  desc "Terminal interface for the .http files in your repository"
  homepage "https://github.com/chriha/httpick"
  # Homebrew would read 64 from the file name.
  version "$version"
  license "MIT"

  uses_from_macos "curl"

  on_macos do
    on_arm do
$darwin_arm64
    end
    on_intel do
$darwin_amd64
    end
  end

  on_linux do
    on_arm do
$linux_arm64
    end
    on_intel do
$linux_amd64
    end
  end

  def install
    bin.install "httpick"
    prefix.install "licenses"
  end

  test do
    assert_match version.to_s, shell_output("#{bin}/httpick --version")
  end
end
EOF
