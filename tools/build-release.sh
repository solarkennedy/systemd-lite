#!/bin/bash
# Build the release binaries into dist/: systemd-lite-amd64, systemd-lite-arm64 and
# SHA256SUMS. Builds are reproducible: a pinned toolchain, Cargo.lock, a fresh target
# directory and no local paths in the binary, so the same commit gives the same files
# on any machine. To check a release:
#
#   git checkout v0.3.0 && tools/build-release.sh 0.3.0
#   curl -sL https://github.com/solarkennedy/systemd-lite/releases/download/v0.3.0/SHA256SUMS | diff - dist/SHA256SUMS
set -euo pipefail

# Changing this changes the binaries; the release notes record it.
toolchain=1.99.1

here=$(cd "$(dirname "$0")/.." && pwd)
cd "$here"
version=${1:-$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)}

export RUSTUP_TOOLCHAIN=$toolchain
export PATH=$HOME/.cargo/bin:$PATH
rustup toolchain install --profile minimal "$toolchain" >/dev/null 2>&1 || true
rustup target add --toolchain "$toolchain" x86_64-unknown-linux-musl aarch64-unknown-linux-musl >/dev/null

cargo_home=${CARGO_HOME:-$HOME/.cargo}
export RUSTFLAGS="--remap-path-prefix=$here=/systemd-lite --remap-path-prefix=$cargo_home=/cargo"
export CARGO_TARGET_DIR=$here/dist/build
export SOURCE_DATE_EPOCH=$(git log -1 --format=%ct)

rm -rf dist
mkdir -p dist
for arch in amd64:x86_64 arm64:aarch64; do
    name=${arch%%:*}
    target=${arch#*:}-unknown-linux-musl
    echo "== building $name ($target)"
    if ! log=$(cargo build --quiet --locked --release --target "$target" \
        --features linux_eventfd --bin systemd-lite 2>&1); then
        echo "$log" >&2
        exit 1
    fi
    cp "$CARGO_TARGET_DIR/$target/release/systemd-lite" "dist/systemd-lite-$name"
done
rm -rf "$CARGO_TARGET_DIR"

dist/systemd-lite-amd64 --version | grep -qx "systemd-lite $version" \
    || { echo "dist/systemd-lite-amd64 --version is not $version" >&2; exit 1; }
(cd dist && sha256sum systemd-lite-amd64 systemd-lite-arm64 > SHA256SUMS)
ls -l dist
cat dist/SHA256SUMS
