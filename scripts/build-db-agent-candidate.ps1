$ErrorActionPreference = 'Stop'
if ([Environment]::OSVersion.Platform -ne 'Win32NT') {
    throw 'This candidate targets Windows x64.'
}

$tauriDir = Join-Path $PSScriptRoot '../src-tauri'
$manifest = Join-Path $tauriDir 'db-agent-candidate/Cargo.toml'
$staging = Join-Path $tauriDir 'target/db-agent-candidate'
$target = 'x86_64-pc-windows-msvc'

# Tauri resolves externalBin with the target suffix and installs the unsuffixed name.
cargo build --release --offline --locked --manifest-path $manifest --target $target --target-dir $staging
if ($LASTEXITCODE -ne 0) {
    exit $LASTEXITCODE
}

$source = Join-Path $staging "$target/release/opspub-db-agent.exe"
$sidecar = Join-Path $staging "opspub-db-agent-$target.exe"
Copy-Item -LiteralPath $source -Destination $sidecar -Force
Get-FileHash -LiteralPath $sidecar -Algorithm SHA256
