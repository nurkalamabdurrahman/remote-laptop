@echo off
setlocal
if /I "%~1"=="--no-admin" goto :run_server
net session >nul 2>&1
if errorlevel 1 (
  echo [REMOTE.LAPTOP] Meminta izin Administrator untuk Firewall LAN ^& Task Manager...
  powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -Verb RunAs"
  exit /b
)

:run_server
title REMOTE.LAPTOP // HOST SERVER (PURE LOCAL LAN + OPTIONAL INTERNET)
cd /d "%~dp0"
if not exist "host-agent\target\release\remote-laptop.exe" (
  echo [ERROR] host-agent\target\release\remote-laptop.exe tidak ditemukan!
  pause
  exit /b 1
)

echo [REMOTE.LAPTOP] Membersihkan rule Public Block ^("remote-laptop"^) ^& membuka Firewall LAN...
netsh advfirewall firewall delete rule name="remote-laptop" >nul 2>&1
netsh advfirewall firewall delete rule name="RemoteLaptop-8080" >nul 2>&1
netsh advfirewall firewall delete rule name="RemoteLaptop-App" >nul 2>&1
netsh advfirewall firewall add rule name="RemoteLaptop-8080" dir=in action=allow protocol=TCP localport=8080 profile=any >nul 2>&1
netsh advfirewall firewall add rule name="RemoteLaptop-App" dir=in action=allow program="%~dp0host-agent\target\release\remote-laptop.exe" profile=any >nul 2>&1
if errorlevel 1 (
  echo [FIREWALL WARN] Gagal mengatur Firewall - pastikan dijalankan sebagai Administrator.
) else (
  echo [FIREWALL OK] Port 8080 ^& remote-laptop.exe diizinkan di profil Private + Public.
)

taskkill /F /IM remote-laptop.exe >nul 2>&1
echo.
echo Memulai REMOTE.LAPTOP (Administrator: Pure Local IP 0.0.0.0:8080 ^& Anti-Sleep 24/7)...
echo PENTING: JANGAN TUTUP JENDELA INI selama sedang me-remote laptop!
echo Site Server ^& QR Barcode akan terbuka otomatis di browser PC.
"host-agent\target\release\remote-laptop.exe" --mode=both
pause
endlocal
