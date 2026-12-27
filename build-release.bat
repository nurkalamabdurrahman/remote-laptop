@echo off
setlocal
cd /d "%~dp0"

echo ========================================================
echo   BUILD REMOTE.LAPTOP v1.7.4 (CLEAN WEB + HOST)
echo ========================================================

where npm >nul 2>&1
if errorlevel 1 (
  echo [ERROR] Node.js / npm tidak ditemukan! Instal Node.js 20+ terlebih dahulu.
  exit /b 1
)

echo [1/3] Building web-client (TypeScript + Vite)...
pushd web-client
if not exist "node_modules\.bin\tsc.cmd" (
  echo       node_modules belum ditemukan, menjalankan instalasi dependensi npm...
  if exist "package-lock.json" (
    call npm ci
  ) else (
    call npm install
  )
  if errorlevel 1 (
    popd
    echo [ERROR] Instalasi dependensi web-client gagal! Pastikan Node.js 20+ dan koneksi internet aktif.
    exit /b 1
  )
)
call npm run build
if errorlevel 1 (
  popd
  echo [ERROR] Build web-client gagal!
  exit /b 1
)
popd

echo [2/3] Setting Rust toolchain environment...
if exist "%USERPROFILE%\.cargo\bin" (
  set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
)
if exist "%USERPROFILE%\.w64devkit\w64devkit\bin" (
  set "PATH=%USERPROFILE%\.w64devkit\w64devkit\bin;%PATH%"
)
set "GNU_SELF_CONTAINED=%USERPROFILE%\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\lib\self-contained"
if exist "%GNU_SELF_CONTAINED%" (
  set "LIBRARY_PATH=%GNU_SELF_CONTAINED%"
)

where cargo >nul 2>&1
if errorlevel 1 (
  echo [ERROR] Rust / cargo tidak ditemukan! Instal Rust toolchain terlebih dahulu.
  exit /b 1
)

"%SystemRoot%\System32\tasklist.exe" /FI "IMAGENAME eq remote-laptop.exe" /NH 2>nul | "%SystemRoot%\System32\find.exe" /I "remote-laptop.exe" >nul
if not errorlevel 1 (
  echo [WARN] remote-laptop.exe sedang berjalan. Tutup dulu dari System Tray agar file bisa ditimpa.
  exit /b 20
)

echo [3/3] Building host-agent release binary...
pushd host-agent
cargo build --release -j 1
if errorlevel 1 (
  popd
  echo [ERROR] Build host-agent gagal!
  exit /b 1
)
popd

echo [SELESAI] Jalankan start-remote.bat untuk memakai REMOTE.LAPTOP v1.7.4.
endlocal
