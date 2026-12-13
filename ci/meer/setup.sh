#!/usr/bin/env bash
# Prepares a GitHub-hosted Linux x86_64 runner for .github/workflows/meer-ci.yml: the workspace's Rust
# toolchain, protoc (datadog-protos runs it) and cargo-nextest. Both archives are pinned by sha256.
# The versions are upstream's: protoc as in .github/workflows/docs.yml, nextest as in the Makefile.
set -euo pipefail

PROTOC_VERSION=29.3
PROTOC_SHA256=3e866620c5be27664f3d2fa2d656b5f3e09b5152b42f1bedbf427b333e90021a
NEXTEST_VERSION=0.9.152
NEXTEST_SHA256=d039b43c3e0958441b6ad0a39c8884d018b3d2e8fb9928f209074b1100b5e17a

fetch() { # fetch <url> <sha256> <file>
  curl --proto '=https' -sSfL --retry 5 --retry-all-errors -o "$3" "$1"
  echo "$2  $3" | sha256sum -c -
}

tools="$RUNNER_TEMP/tools"
mkdir -p "$tools/bin"
fetch "https://github.com/protocolbuffers/protobuf/releases/download/v$PROTOC_VERSION/protoc-$PROTOC_VERSION-linux-x86_64.zip" \
  "$PROTOC_SHA256" "$RUNNER_TEMP/protoc.zip"
unzip -q "$RUNNER_TEMP/protoc.zip" -d "$tools"
fetch "https://github.com/nextest-rs/nextest/releases/download/cargo-nextest-$NEXTEST_VERSION/cargo-nextest-$NEXTEST_VERSION-x86_64-unknown-linux-gnu.tar.gz" \
  "$NEXTEST_SHA256" "$RUNNER_TEMP/nextest.tar.gz"
tar -xzf "$RUNNER_TEMP/nextest.tar.gz" -C "$tools/bin"
echo "$tools/bin" >> "$GITHUB_PATH"

rustup toolchain install "$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)" \
  --profile minimal --component clippy,rustfmt --no-self-update
