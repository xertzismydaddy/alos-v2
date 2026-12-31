# ALOS V2 — experimental source release 0.2.0

Changes relative to ALOS DESTROY:
- Shared TCP listener across workers on Windows and other non-Linux systems; Linux retains SO_REUSEPORT. AK_WORKERS controls the demo and benchmark worker count. Try 1, 2, 4 and 8 workers on the same hardware.
- HTTP/2 performs one additional bounded connection poll after a batch of ready stream tasks, aiming to reduce response flush delay. This may increase CPU usage under some workloads.
- Borrowed JSON echo strings avoid allocating owned strings for unescaped input.
- Rate limiter uses 64 independently locked, randomly hashed shards, each capped at 256 peer entries. A busy shard can reject new peers earlier than the old global cap. Same-IP traffic still contends on one lock.
- Optional fat-LTO performance profile. Existing native build scripts retain the normal release profile.
- Benchmark example can enforce TLS 1.3 using AK_TLS13_ONLY=1. Existing ring encryption, certificate checks, mTLS and disabled early data are retained. No new cipher implementation or verified TLS acceleration.

## Build and test
Windows PowerShell: `powershell -ExecutionPolicy Bypass -File .\build-native.ps1`
Optional native fat LTO: `$env:RUSTFLAGS='-C target-cpu=native'; cargo build --locked --profile performance --examples; cargo build --locked --profile performance; cargo test --locked --profile performance`
Use a fresh PowerShell session for portable builds. Native binaries are host-specific.

## Benchmark integrity
The CSVs under bench/ are historical predecessor measurements, not V2 results. The existing Linux comparison scripts validate text and dynamic JSON responses; HTTP2=1 selects the TLS 1.3 HTTP/2 driver. Use identical worker counts, CPU affinity, certificates, load, and hardware for both servers. The supplied scripts do not cover all eight workloads in the competitor screenshot. Do not infer file or POST results from GET tests.

## Validation status
Source edits and ZIP integrity only. No Rust compiler or dependency build was available in the editing environment. Compilation, Windows shared-listener behavior, tests, and performance remain unverified. HTTP/3 still uses one UDP endpoint. No claim of superiority over ALOS.
