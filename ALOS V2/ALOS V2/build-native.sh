#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")"
export RUSTFLAGS="${RUSTFLAGS:-} -C target-cpu=native"
cargo build --locked --release --examples
cargo build --locked --release
cargo test --locked --release
