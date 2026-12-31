#!/usr/bin/env bash
# Run with two executables, paths to the release example and the ALOS adapter.
set -euo pipefail
killer=$1
alos=$2
: "${SERVER_CPUS:=0,2,4,6}" "${CLIENT_CPUS:=8,10,12,14,16-27}" "${SECONDS_PER_TEST:=5}" "${ROUNDS:=4}" "${CONNECTIONS:=256}"
client=$(mktemp)
pid=
cleanup(){
  if [[ -n "$pid" ]]; then kill "$pid" 2>/dev/null || true; wait "$pid" || true; fi
  rm -f "$client"
}
trap cleanup EXIT
driver=load.go; extra=''
if [[ ${HTTP2:-0} == 1 ]]; then
  driver=load_h2.go
  extra=',streams_per_connection'
  export STREAMS="${STREAMS:-8}"
fi
CGO_ENABLED=0 go build -o "$client" "$(dirname "$0")/$driver"
echo 'round,server,workload,connections,seconds,requests_per_second,p50_us,p99_us'$extra
for ((round=1;round<=ROUNDS;round++)); do
  order=(killer alos)
  if ((round%2==0)); then order=(alos killer); fi
  for name in "${order[@]}"; do
    taskset -c "$SERVER_CPUS" "${!name}" >&2 &
    pid=$!
    sleep .5
    kill -0 "$pid"
    for path in text json; do
      row=$(taskset -c "$CLIENT_CPUS" "$client" "$path" "$CONNECTIONS" "$SECONDS_PER_TEST")
      kill -0 "$pid"
      echo "$round,$name,$row"
    done
    kill -TERM "$pid"
    wait "$pid" || [[ $? -eq 143 ]]
    pid=
  done
done
