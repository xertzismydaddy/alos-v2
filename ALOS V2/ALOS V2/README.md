# Alos V2

A Rust framework and example application for small HTTP APIs. This is an independent experiment based on Rift. The name is a project title, not a performance guarantee.

## Start with HTTPS

```sh
cargo build --locked --release
bash https-local.sh
```

Open https://127.0.0.1:18443/ to see the negotiated protocol. The script uses a fresh self-signed development certificate and TLS 1.3 only. It prints a certificate fingerprint and a curl command with the correct certificate for this run. Browsers can show a trust warning. No trust store is changed. The private key is temporary. For a trusted site, use your own certificate as described below.

## Plain HTTP

Use Rust 1.101 or newer with a native C toolchain and linker. Tested on Linux x86-64.

```sh
cargo run --locked --release -- 127.0.0.1:18088
```

Open [the local console](http://127.0.0.1:18088/). Send requests from the lab to try JSON, delayed handlers, a WebSocket echo and a stream of events. Ctrl+C stops the server. The default address without arguments is 127.0.0.1:8080.

```sh
curl 'http://127.0.0.1:18088/users/42?name=Ada+Lovelace'
curl -H 'Content-Type: application/json' -d '{"message":"hello"}' http://127.0.0.1:18088/echo
curl -N http://127.0.0.1:18088/events
```

## Use the library

Add `alos-v2 = { path = "../alos-v2" }` to another crate, or edit [the demo](src/main.rs).

```rust
use alos_v2::{App, Method, Reply, Server};

fn main() -> std::io::Result<()> {
    let api = App::new()
        .rate_limit(100, 200)
        .gzip()
        .get("/", |_| "Hello, World!")
        .get("/users/{id}", |r| Reply::json(r.param("id")))
        .route_async(Method::GET, "/hello", async |r| {
            let name = r.query("name").unwrap_or("world".into());
            Reply::text(format!("Hello, {name}!"))
        });
    Server::default().run("127.0.0.1:8080".parse().unwrap(), api)
}
```

### Application behavior

- Path routing uses matchit. Static paths take precedence. GET supplies HEAD unless overridden. A method mismatch returns 405 with Allow. Parameters retain percent escapes. Query values use form decoding.
- Guards run in registration order before body collection. Capture an Arc in a closure to share application state. Keep synchronous code short. Timers cannot interrupt blocking handlers.
- `Reply::stream` sends a stream of Bytes with transport backpressure. The demo emits five server-sent events. Request bodies and proxy responses are buffered.
- `App::websocket` supports HTTP/1.1 upgrades. The example echoes text and binary messages. Each registered WebSocket route has 512 slots, a ten-minute lifetime and 1 MiB message and frame limits.
- `App::rate_limit` implements per-peer token buckets bounded to 16,384 IP entries. The demo uses 5,000 requests per second with a burst of 10,000. A reverse proxy shares one peer budget across clients unless you implement a trusted identity layer.
- `App::gzip` negotiates compression for buffered 200 responses of at least 1 KiB when smaller. Avoid enabling it on responses combining secrets with attacker-controlled inputs.
- The optional dashboard counters measure routed traffic and handler time. They include the polling client. They exclude guard rejections, body collection, protocol errors and network transmission.

### Encrypted transport

Supply a matching PEM chain and unencrypted key outside the source directory. The demo requires both variables or neither.

```sh
AK_CERT=/path/to/chain.pem AK_KEY=/path/to/key.pem cargo run --release --locked -- 127.0.0.1:18443
```

`Server::run_tls` serves HTTP/1.1 and HTTP/2 with ALPN on TCP, and HTTP/3 on UDP at the same port. The server advertises HTTP/3 through Alt-Svc. Plain `run` serves HTTP/1.1 only. The TLS provider is rustls with ring. There is no automatic certificate management or post-quantum key exchange configured.

Use `Server::run_secure` with `TlsConfig::new(chain, key)` for additional controls.

- `AK_TLS13_ONLY=1` or `.tls13_only()` requires TLS 1.3. Otherwise TLS 1.2 is also supported over TCP.
- `AK_CLIENT_CA=/path/to/client-ca.pem` or `.require_client_ca(path)` requires a valid client certificate. This authenticates the connection. Application authorization remains separate.
- On Unix, replace the PEM files and send SIGHUP to the application process. Successful reloads replace TCP and QUIC credentials and session caches for new connections. Existing connections continue. A parse error or key mismatch keeps the previous credentials. Verify names, validity dates and trust separately.
- TCP and QUIC use separate bounded resumption caches. Early data is disabled. HTTP/2 streams are processed in batches and yielding handlers run as local tasks.

### Backend pool

Set `AK_BACKENDS=127.0.0.1:9001,127.0.0.1:9002` to route GET /proxy/* to two fixed HTTP origins. The application preserves the complete path, including /proxy/, and query. The client uses connection pooling, round-robin selection and a 1 MiB response limit. Only a small header allowlist passes through. Cookies and authorization are excluded. Use trusted API backends only. This proxy lacks active health checks, retries, upstream TLS and streaming.

### Limits and validation

Linux TCP workers use SO_REUSEPORT, each with a current-thread Tokio runtime. Optional CPU pinning is best effort. On Windows and other non-Linux platforms workers share a cloned TCP listener (experimental). The demo defaults to up to four workers; set AK_WORKERS to override. HTTP/3 uses a single UDP endpoint on worker zero. Default limits include 512 connections per TCP worker plus a separate 512 QUIC connections, 128 HTTP/2 streams and 64 HTTP/3 bidirectional streams per connection, 16 KiB of headers and 1 MiB per request body. Concurrent buffers can add up. The default HTTP/1 header deadline and request deadline are 10 seconds each. HTTP/3 has a 10-second whole-stream timeout. TCP has a 5-second shutdown drain. QUIC and upgraded sockets can close during shutdown.

This is experimental software. Keep the demo local. The console, metrics and echo routes are unauthenticated. Before public use, review origin checks, authentication, memory budgets, slow-client behavior, logging, dependency updates and traffic controls. Long-running load, Internet exposure, full protocol conformance and independent security review remain unverified.

```sh
cargo test --locked
bash tests/tls.sh
cargo build --locked --release
python3 tests/tls_policy.py "${CARGO_TARGET_DIR:-target}/release/alos-v2"
cargo clippy --locked --all-targets -- -D warnings
```

The TLS test needs OpenSSL and HTTP/2-enabled curl. It creates a temporary certificate and deletes it on exit. See [benchmarks](bench/README.md) for the two-route comparison and its limitations.
