@echo off
setlocal

if /I not "%~1"=="--no-admin" (
  net session >nul 2>&1
  if %errorlevel% neq 0 (
    echo [REMOTE.LAPTOP] Requesting Administrator privilege for Task Manager / elevated apps...
    powershell -NoProfile -Command "Start-Process -FilePath '%~f0' -Verb RunAs"
    exit /b
  )
)

cd /d "%~dp0"

if not exist "node_modules" (
  echo [REMOTE.LAPTOP] Installing dependencies...
  call npm install
)

if not exist "dist\index.html" (
  echo [REMOTE.LAPTOP] Building application...
  call npm run build
) else if not exist "server\native\WinBridge.exe" (
  echo [REMOTE.LAPTOP] Compiling native Windows bridge...
  call npm run build:bridge
)

echo [REMOTE.LAPTOP] Stopping any previous server on port 3847...
powershell -NoProfile -Command "$conns = Get-NetTCPConnection -LocalPort 3847 -State Listen -ErrorAction SilentlyContinue; foreach ($c in $conns) { Stop-Process -Id $c.OwningProcess -Force -ErrorAction SilentlyContinue }; Get-Process WinBridge -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue"

echo [REMOTE.LAPTOP] Launching Chrome Host Console and Node server...
start "" cmd /c "timeout /t 2 /nobreak >nul && start chrome.exe http://localhost:3847/?mode=host"
node server/index.js
endlocal
