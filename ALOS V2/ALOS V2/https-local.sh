#!/usr/bin/env bash
# A disposable, loopback-only development certificate. No trust store changes.
set -euo pipefail
umask 077
exe=${1:-target/release/alos-v2}
if [[ ! -x $exe ]]; then echo "Build with cargo build --locked --release first." >&2; exit 1; fi
dir=$(mktemp -d)
pid=''
cleanup(){
  if [[ -n $pid ]]; then kill -TERM "$pid" 2>/dev/null || true; wait "$pid" || true; fi
  rm -f "$dir/cert.pem" "$dir/key.pem"
  rmdir "$dir"
}
trap cleanup EXIT
trap 'exit 0' INT TERM
export AK_CERT="$dir/cert.pem" AK_KEY="$dir/key.pem" AK_TLS13_ONLY=1
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:prime256v1 -nodes -days 2 \
 -subj /CN=localhost -addext 'subjectAltName=DNS:localhost,IP:127.0.0.1' \
 -addext 'basicConstraints=critical,CA:FALSE' -addext 'extendedKeyUsage=serverAuth' \
 -keyout "$AK_KEY" -out "$AK_CERT"
echo "Local HTTPS uses a self-signed certificate. Windows trust settings are unchanged."
openssl x509 -in "$AK_CERT" -noout -fingerprint -sha256
echo "Check from WSL: curl --cacert $AK_CERT --http2 https://127.0.0.1:18443/health"
"$exe" 127.0.0.1:18443 &
pid=$!
wait "$pid"
pid=''
