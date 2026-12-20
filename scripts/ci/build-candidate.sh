#!/usr/bin/env bash
set -euo pipefail
# Native Linux only: the very same executable orchestrates and executes checks.
source .github/docker/ayni-builder.versions
output="${1:?candidate output directory required}"
platform="${2:?platform required}"
mkdir -p "$output"
output="$(cd "$output" && pwd)"
case "$platform/$(uname -m)" in
  linux/amd64/x86_64|linux/arm64/aarch64) ;;
  *) echo "candidate builds require a matching native Linux runner" >&2; exit 1 ;;
esac
# PRs restore dependencies prepared by the default branch. Publication never consumes them.
mkdir -p .ayni/ci-cargo
docker run --rm --platform "$platform" --user "$(id -u):$(id -g)" \
  --env CARGO_HOME=/workspace/.ayni/ci-cargo \
  --env CARGO_TARGET_DIR=/workspace/.ayni/ci-target \
  --volume "$PWD:/workspace" --workdir /workspace "$RUST_BUILDER_IMAGE" \
  cargo build --locked --release -p ayni-cli
cp .ayni/ci-target/release/ayni "$output/ayni"
cp LICENSE "$output/"
echo "cli=$output/ayni" >> "$GITHUB_OUTPUT"
"$output/ayni" env lock --check
