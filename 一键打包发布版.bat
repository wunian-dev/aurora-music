@echo off
setlocal
cd /d "%~dp0"
title Aurora Music - Release Build

rem --- locate toolchain: node / cargo are often installed but NOT on PATH ---
set "PATH=%ProgramFiles%\nodejs;%LOCALAPPDATA%\Programs\nodejs;%USERPROFILE%\.cargo\bin;%PATH%"
call :ADD_WORKBUDDY_NODE

echo ============================================================
echo   Aurora Music - Release Build
echo   output: release\Aurora Music.exe (single file)
echo ============================================================
echo.

where node >nul 2>nul
if errorlevel 1 goto NO_NODE
where cargo >nul 2>nul
if errorlevel 1 goto NO_CARGO

if exist "node_modules" goto BUILD
echo [1/3] Installing frontend dependencies...
call npm install --no-audit --no-fund
if errorlevel 1 goto NPM_FAIL

:BUILD
echo [2/3] Building release (3-6 min on first run)...
call npx tauri build --no-bundle
if errorlevel 1 goto BUILD_FAIL

echo [3/3] Copying executable...
if not exist "release" mkdir "release"
copy /y "src-tauri\target\release\aurora-music.exe" "release\Aurora Music.exe" >nul
if errorlevel 1 goto COPY_FAIL

echo.
echo Done: %CD%\release\Aurora Music.exe
echo.
echo For an NSIS installer (needs GitHub access for toolchain):
echo     npx tauri build --bundles nsis
echo.
pause
exit /b 0

:NO_NODE
echo [ERROR] Node.js not found. Install Node 18+ : https://nodejs.org
goto FAIL

:NO_CARGO
echo [ERROR] Rust/Cargo not found. Install : https://rustup.rs
goto FAIL

:NPM_FAIL
echo [ERROR] npm install failed. Check network / registry.
goto FAIL

:BUILD_FAIL
echo.
echo [ERROR] Build failed. See output above.
goto FAIL

:COPY_FAIL
echo.
echo [ERROR] Cannot copy exe - close the running app and retry.
goto FAIL

:FAIL
echo.
pause
exit /b 1

:ADD_WORKBUDDY_NODE
set "WB_NODE_BASE=%USERPROFILE%\.workbuddy\binaries\node"
if exist "%WB_NODE_BASE%\current\node.exe" set "PATH=%WB_NODE_BASE%\current;%PATH%"
if not exist "%WB_NODE_BASE%\versions" exit /b 0
for /f "delims=" %%D in ('dir /b /ad /o-n "%WB_NODE_BASE%\versions" 2^>nul') do (
    if exist "%WB_NODE_BASE%\versions\%%D\node.exe" (
        set "PATH=%WB_NODE_BASE%\versions\%%D;%PATH%"
        exit /b 0
    )
)
exit /b 0
