@echo off
setlocal
cd /d "%~dp0"

echo ========================================================
echo   BUILD REMOTE.LAPTOP v1.6.1 (CLEAN WEB + HOST)
echo ========================================================

echo [1/3] Building web-client (TypeScript + Vite)...
pushd web-client
call npm run build
if errorlevel 1 (
  popd
  echo [ERROR] Build web-client gagal!
  exit /b 1
)
popd

echo [2/3] Setting Rust GNU toolchain environment...
set "PATH=%USERPROFILE%\.cargo\bin;%USERPROFILE%\.w64devkit\w64devkit\bin;%PATH%"
set "LIBRARY_PATH=%USERPROFILE%\.rustup\toolchains\stable-x86_64-pc-windows-gnu\lib\rustlib\x86_64-pc-windows-gnu\lib\self-contained"

tasklist /FI "IMAGENAME eq remote-laptop.exe" /NH 2>nul | find /I "remote-laptop.exe" >nul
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

echo [SELESAI] Jalankan start-remote.bat untuk memakai REMOTE.LAPTOP v1.6.1.
endlocal
