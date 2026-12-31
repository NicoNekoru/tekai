#!/usr/bin/env bash
# Install the pinned cargo-nextest binary (one universal build for both Macs).
set -euo pipefail
[[ "$(uname -s)" == Darwin ]]
version=0.9.155
work="$(mktemp -d "${RUNNER_TEMP:?}/tekai-nextest.XXXXXX")"
cd "$work"
curl --fail --silent --show-error --location --proto '=https' --retry 8 \
  --connect-timeout 15 --max-time 90 --output nextest.tar.gz \
  "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-$version/cargo-nextest-$version-universal-apple-darwin.tar.gz"
echo 'af610191a52cf5a939385b49f5bdb2eea2800235a19ec71ea2a0e4e34fe0fec2  nextest.tar.gz' | shasum -a 256 -c -
mkdir bin
tar -xzf nextest.tar.gz -C bin cargo-nextest
bin/cargo-nextest --version
echo "$work/bin" >> "${GITHUB_PATH:?}"
