# Alos Killer and ALOS HTTP

## HTTP/2 with TLS 1.3

| Route | Alos Killer req/s | ALOS HTTP req/s | Difference vs ALOS | p99 µs, Killer / ALOS |
|---|---:|---:|---:|---:|
| Plaintext | 477,054.0 | 594,787.5 | -19.79% | 3,556.5 / 3,065.0 |
| Dynamic JSON | 464,155.5 | 605,008.0 | -23.28% | 3,359.5 / 2,956.0 |

[Final trials](h2.csv) and [before tuning](h2-before.csv) use 64 persistent TLS connections and eight concurrent request loops per connection. Both servers use the same temporary EC certificate within a run. The client requires a trusted certificate chain matching localhost, negotiated ALPN h2, HTTP/2 response semantics, TLS 1.3, status 200 and the expected body on every request. Any failure aborts the run. The client reads the entire response. Request construction, scheduling and verification are part of latency. Connections are established before timing. These figures exclude handshake cost.

Each server ran alone on the same four logical CPUs. The load client used a separate CPU set. Four rounds alternate order with one second of warmup and five seconds of measurement per workload. All results are local WSL2 loopback, with AVX2 available and no AVX-512 exposed. This cannot measure another machine's AVX-512 code path. CPU scheduling, connection distribution, client load and other processes on the host can affect results. The test does not measure real applications, remote latency or databases.

The second build batches ready HTTP/2 streams, advertises HTTP/3 once per connection and uses mimalloc in both the example server and demo binary. Before tuning, the local HTTP/2 medians were 452,807 versus 577,780.5 requests/s for text and 442,003 versus 599,645 for JSON (Alos Killer versus ALOS HTTP).

[HTTP/1.1 over TLS 1.3](h1-tls-before.csv) was measured separately before tuning, with 256 connections and one outstanding request per connection. All 16 complete rows passed validation. The shell runner reported an end-of-file error after emitting the final row when the script was edited to add HTTP/2 support. The HTTP/2 runs used the finished script. To rerun HTTP/1.1 over TLS, use the same TLS command below without the three environment overrides.

## Historical HTTP/1.1 results without TLS

| Workload | Server | Median requests/s | p50 | p99 |
|---|---|---:|---:|---:|
| Plaintext | Alos Killer | 645,289 | 344.5 µs | 1,360.5 µs |
| Plaintext | ALOS HTTP | 654,974 | 334.5 µs | 1,443 µs |
| JSON | Alos Killer | 630,020.5 | 352 µs | 1,363 µs |
| JSON | ALOS HTTP | 672,970.5 | 326 µs | 1,375 µs |

Compared with ALOS HTTP in [the earlier unencrypted run](results.csv), Alos Killer served 1.48% fewer plaintext requests and 6.38% fewer JSON requests per second. Its median p99 was lower on both tests. All 16 trials passed response validation. Run-to-run variance was considerable, so small differences should be treated as inconclusive.

[The first run](before.csv) preceded changes to the host parser, timer setup and event loop. It recorded throughput differences of −1.05% and −6.15% against its own ALOS control. These experiments do not demonstrate an overall speed advantage. Use `python3 bench/summary.py bench/results.csv` to verify the final figures.

## Method

The adapters in [examples/bench.rs](../examples/bench.rs) and [alos.go](alos.go) expose the same two GET routes. The harness uses HTTP/1.1 over loopback with 256 persistent connections. Each has one outstanding request. Every response must have status 200, matching Content-Length and the exact expected body. A failure aborts the run. Plaintext is 13 bytes. The JSON route extracts a six-digit ID and serializes a one-field struct on every request. IDs vary by connection. Neither adapter caches the JSON body. Default server headers differ.

Four rounds alternate server order, with a fresh server process per turn. Each workload gets a one-second warmup followed by five measured seconds. Both use four workers and four listeners. The Linux CPU affinity mask is 0,2,4,6 for each server. Alos Killer pins each worker within that set. ALOS schedules inside the same mask. The Go load generator uses 8,10,12,14,16-27. ALOS's per-IP limits are raised for the loopback client. Other framework defaults differ. The benchmark apps enable only the two routes. The dashboard, rate limits in the demo, compression and metrics are excluded. These historical HTTP/1.1 results were measured before the TLS updates.

Results summarize the median of four trial throughputs and the median of the four within-trial latency percentiles. Latency includes client scheduling and validation. The closed-loop client counts only requests started and completed in the measurement window. Histogram resolution is one microsecond, capped at 100 ms. These are short local measurements on a shared host. They may be client-limited and do not establish peak capacity, statistical significance or performance on unrelated workloads.

## Reproduce the tests

Tested under Linux on WSL2 with Rust 1.101.0 and Go 1.26.9. Use a Linux x86-64 host, an unused local port 18191, Rust with a working linker, Go, Bash, Git, taskset and Python 3. Run from the crate root. Change SERVER_CPUS and CLIENT_CPUS for your CPU topology. Keep four distinct cores for the server.

```sh
set -eu
export GOTOOLCHAIN=go1.26.9 CGO_ENABLED=0
cargo build --locked --release --example bench
mkdir -p bench/bin
git clone https://github.com/guno1928/alos-http.git bench/bin/alos
git -C bench/bin/alos checkout --detach 73b2a1f24660aeda5286c6f70b772751ab788dc3
go -C bench/bin/alos build -o "$PWD/bench/bin/server" "$PWD/bench/alos.go"
bash bench/run.sh "${CARGO_TARGET_DIR:-target}/release/examples/bench" bench/bin/server > bench/bin/run.csv
python3 bench/summary.py bench/bin/run.csv
HTTP2=1 CONNECTIONS=64 STREAMS=8 bash bench/tls.sh "${CARGO_TARGET_DIR:-target}/release/examples/bench" bench/bin/server > bench/bin/h2.csv
python3 bench/summary.py bench/bin/h2.csv
```

The comparison uses [ALOS HTTP at the pinned commit](https://github.com/guno1928/alos-http/tree/73b2a1f24660aeda5286c6f70b772751ab788dc3). This is a separate experiment from the project's published benchmark suite.
