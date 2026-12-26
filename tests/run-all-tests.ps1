$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot

Write-Host "=====================================================" -ForegroundColor Cyan
Write-Host "  REMOTE.LAPTOP // COMPLETE FEATURE TEST SUITE" -ForegroundColor Cyan
Write-Host "=====================================================" -ForegroundColor Cyan

# 1. Web Client build + Node TypeScript unit tests
Write-Host "`n[1/4] web-client: npm run build..." -ForegroundColor Yellow
Push-Location (Join-Path $root "web-client")
if (!(Test-Path "node_modules\.bin\tsc.cmd")) {
    Write-Host "      node_modules belum ditemukan, menginstal dependensi npm..." -ForegroundColor DarkYellow
    if (Test-Path "package-lock.json") {
        npm ci
    } else {
        npm install
    }
    if ($LASTEXITCODE -ne 0) { Pop-Location; exit $LASTEXITCODE }
}
npm run build
if ($LASTEXITCODE -ne 0) { Pop-Location; exit $LASTEXITCODE }

Write-Host "`n[2/4] web-client: npm test (protocol, watchdog, touch/zoom/keyboard)..." -ForegroundColor Yellow
npm test
if ($LASTEXITCODE -ne 0) { Pop-Location; exit $LASTEXITCODE }
Pop-Location

# 2. Rust toolchain env (portable for GNU or MSVC installs)
$cargoBin = Join-Path $env:USERPROFILE ".cargo\bin"
if (Test-Path $cargoBin) {
    $env:PATH = "$cargoBin;$env:PATH"
}
$w64Bin = Join-Path $env:USERPROFILE ".w64devkit\w64devkit\bin"
if (Test-Path $w64Bin) {
    $env:PATH = "$w64Bin;$env:PATH"
}
$gnuLib = Join-Path $env:USERPROFILE ".rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\lib\self-contained"
if (Test-Path $gnuLib) {
    $env:LIBRARY_PATH = $gnuLib
}

# 3. Rust unit tests (video H.264/JPEG, audio Opus/ADPCM, WebRTC pacer/BWE, protocol, input)
Write-Host "`n[3/4] host-agent: unit tests (cargo test --bin remote-laptop)..." -ForegroundColor Yellow
Push-Location (Join-Path $root "host-agent")
cargo test -j 2 --bin remote-laptop
if ($LASTEXITCODE -ne 0) { Pop-Location; exit $LASTEXITCODE }

# 4. Rust live end-to-end integration feature suite
Write-Host "`n[4/4] host-agent: end-to-end feature suite (cargo test --test feature_suite)..." -ForegroundColor Yellow
cargo test -j 2 --test feature_suite -- --nocapture
$rc = $LASTEXITCODE
Pop-Location
if ($rc -ne 0) { exit $rc }

Write-Host "`n=====================================================" -ForegroundColor Green
Write-Host "  ALL TEST SUITES PASSED (0 ERRORS)" -ForegroundColor Green
Write-Host "=====================================================" -ForegroundColor Green
