$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$previous = $env:RUSTFLAGS
try {
    $env:RUSTFLAGS = "$previous -C target-cpu=native".Trim()
    cargo build --locked --release --examples
    if ($LASTEXITCODE -ne 0) { throw 'Example build failed' }
    cargo build --locked --release
    if ($LASTEXITCODE -ne 0) { throw 'Server build failed' }
    cargo test --locked --release
    if ($LASTEXITCODE -ne 0) { throw 'Tests failed' }
} finally { $env:RUSTFLAGS = $previous }
