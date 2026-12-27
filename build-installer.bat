@echo off
setlocal
cd /d "%~dp0"

echo ========================================================
echo   PACKAGING REMOTE.LAPTOP v1.8.0 WINDOWS INSTALLER
echo ========================================================

if /I "%~1"=="--skip-build" (
  echo [1/2] Melewati build rilis (--skip-build)...
) else (
  echo [1/2] Menjalankan build-release.bat...
  call build-release.bat
  if errorlevel 1 (
    echo [ERROR] Build rilis gagal!
    exit /b 1
  )
)

if not exist "host-agent\target\release\remote-laptop.exe" (
  echo [ERROR] host-agent\target\release\remote-laptop.exe tidak ditemukan!
  exit /b 1
)

set "ISCC="
if exist "%LOCALAPPDATA%\Programs\Inno Setup 6\ISCC.exe" set "ISCC=%LOCALAPPDATA%\Programs\Inno Setup 6\ISCC.exe"
if not defined ISCC if exist "%ProgramFiles(x86)%\Inno Setup 6\ISCC.exe" set "ISCC=%ProgramFiles(x86)%\Inno Setup 6\ISCC.exe"
if not defined ISCC if exist "%ProgramFiles%\Inno Setup 6\ISCC.exe" set "ISCC=%ProgramFiles%\Inno Setup 6\ISCC.exe"
if not defined ISCC (
  for /f "delims=" %%I in ('where ISCC.exe 2^>nul') do (
    if not defined ISCC set "ISCC=%%I"
  )
)

if not defined ISCC (
  echo [ERROR] Inno Setup 6 ^(ISCC.exe^) tidak ditemukan!
  echo         Instal dengan: winget install JRSoftware.InnoSetup
  echo         Atau unduh dari: https://jrsoftware.org/isdl.php
  exit /b 1
)

set "TMP_OUT=%TEMP%\rl_iscc_%RANDOM%"
mkdir "%TMP_OUT%" >nul 2>&1

echo [2/2] Mengompilasi installer dengan %ISCC%...
"%ISCC%" "/O%TMP_OUT%" "installer\remote-laptop.iss"
if errorlevel 1 (
  rmdir /s /q "%TMP_OUT%" >nul 2>&1
  echo [ERROR] Kompilasi installer gagal!
  exit /b 1
)

if not exist "dist" mkdir "dist" >nul 2>&1
move /y "%TMP_OUT%\RemoteLaptop-Setup-1.8.0.exe" "dist\RemoteLaptop-Setup-1.8.0.exe" >nul
if errorlevel 1 (
  rmdir /s /q "%TMP_OUT%" >nul 2>&1
  echo [ERROR] Gagal memindahkan installer ke dist\RemoteLaptop-Setup-1.8.0.exe! Tutup file jika sedang dibuka.
  exit /b 1
)
rmdir /s /q "%TMP_OUT%" >nul 2>&1

echo.
echo [SELESAI] Installer tersedia di: dist\RemoteLaptop-Setup-1.8.0.exe
endlocal
