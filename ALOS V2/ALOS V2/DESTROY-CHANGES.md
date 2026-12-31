# ALOS V2 — experimental tuning build

Based on the uploaded TLS edition, not the older plaintext archive. Original uploads are unchanged. Historical CSVs and benchmark documentation describe the original Killer build, not Destroy results.

Changes: HTTP/2 stream concurrency limit 64 → 128, receive stream window 128 KiB and connection window 1 MiB, bounded 128 KiB send buffer; HTTP/1 plaintext vectored writes (TLS retains flattened writes); HTTP/3 body collection avoids intermediate copied Bytes; benchmark example uses supported worker count on Windows. Native CPU build scripts opt in to host-specific compiler optimization. These are tuning hypotheses, not measured speedups. Larger windows and concurrency can increase memory usage. Native binaries may not run on older CPUs. Existing ring TLS, certificate validation, optional mTLS, disabled early data and TLS 1.3 mode are retained; no new crypto implementation or AVX-512 claim.

## Windows
Install Rust stable and its Windows build prerequisites, then run `powershell -ExecutionPolicy Bypass -File .\build-native.ps1` from the extracted directory. This process-only policy does not change machine policy. To run TLS, set AK_CERT and AK_KEY to your PEM paths and AK_TLS13_ONLY=1, then run `target\release\alos-v2.exe 127.0.0.1:18443`. Historical note: this restriction applied to the predecessor; V2 adds experimental shared-listener workers.

## Verification
No Rust compiler or Cargo was available in the editing environment. The new source has not been compiled or tested. Run the build/test scripts before deployment. For fair A/B, use the same hardware, certificate, protocol, worker count, client, load, and validation; the existing bench/run.sh and bench/tls.sh cover text and dynamic JSON. The screenshot's file and POST workloads require matching benchmark adapters and are not covered by those scripts. Compare repeated runs, p99, CPU/request and RAM; no victory is claimed.
