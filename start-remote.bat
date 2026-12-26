@echo off
setlocal
if /I "%~1"=="--no-admin" goto :run_server
net session >nul 2>&1
if errorlevel 1 (
  echo [REMOTE.LAPTOP v1.6.2] Meminta izin Administrator untuk Firewall LAN ^& Task Manager...
  powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -Verb RunAs"
  exit /b
)

:run_server
title REMOTE.LAPTOP v1.6.2 // HOST SERVER
cd /d "%~dp0"

set "EXE_PATH=%~dp0host-agent\target\release\remote-laptop.exe"
if not exist "%EXE_PATH%" (
  echo [ERROR] %EXE_PATH% tidak ditemukan! Jalankan build-release.bat terlebih dahulu.
  pause
  exit /b 1
)

echo [REMOTE.LAPTOP v1.6.2] Mengatur Firewall LAN ^(TCP 8080/8443 + UDP 8081^)...
netsh advfirewall firewall delete rule name="remote-laptop" >nul 2>&1
netsh advfirewall firewall delete rule name="RemoteLaptop-8080" >nul 2>&1
netsh advfirewall firewall delete rule name="RemoteLaptop-8443" >nul 2>&1
netsh advfirewall firewall delete rule name="RemoteLaptop-UDP-8081" >nul 2>&1
netsh advfirewall firewall delete rule name="RemoteLaptop-App" >nul 2>&1
netsh advfirewall firewall add rule name="RemoteLaptop-8080" dir=in action=allow protocol=TCP localport=8080 profile=any >nul 2>&1
netsh advfirewall firewall add rule name="RemoteLaptop-8443" dir=in action=allow protocol=TCP localport=8443 profile=any >nul 2>&1
netsh advfirewall firewall add rule name="RemoteLaptop-UDP-8081" dir=in action=allow protocol=UDP localport=8081 profile=any >nul 2>&1
netsh advfirewall firewall add rule name="RemoteLaptop-App" dir=in action=allow program="%EXE_PATH%" profile=any >nul 2>&1
if errorlevel 1 (
  echo [FIREWALL WARN] Gagal mengatur Firewall - pastikan dijalankan sebagai Administrator.
) else (
  echo [FIREWALL OK] Port TCP 8080/8443 + UDP 8081 diizinkan.
)

taskkill /F /IM remote-laptop.exe >nul 2>&1
echo.
echo Memulai REMOTE.LAPTOP v1.6.2 di System Tray...
start "" /B "%EXE_PATH%" --mode=both --tray
timeout /t 2 >nul
endlocal
