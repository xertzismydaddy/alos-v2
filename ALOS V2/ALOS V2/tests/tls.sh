#!/usr/bin/env bash
set -euo pipefail
dir=$(mktemp -d)
trap 'rm -f "$dir/cert.pem" "$dir/key.pem"; rmdir "$dir"' EXIT
export AK_TEST_CERT="$dir/cert.pem" AK_TEST_KEY="$dir/key.pem"
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 1 \
  -subj /CN=localhost -addext 'subjectAltName=DNS:localhost,IP:127.0.0.1' \
  -addext 'basicConstraints=critical,CA:FALSE' -keyout "$AK_TEST_KEY" -out "$AK_TEST_CERT"
cargo test --locked --test protocols encrypted -- --ignored
