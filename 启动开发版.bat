@echo off
setlocal
cd /d "%~dp0"
title Aurora Music - Dev Mode

rem --- locate toolchain: node / cargo are often installed but NOT on PATH ---
set "PATH=%ProgramFiles%\nodejs;%LOCALAPPDATA%\Programs\nodejs;%USERPROFILE%\.cargo\bin;%PATH%"
call :ADD_WORKBUDDY_NODE

echo ============================================================
echo   Aurora Music - Dev Mode (Tauri 2 + Vite)
echo   - frontend edits hot-reload
echo   - Rust edits rebuild automatically
echo   - close the app window to stop
echo ============================================================
echo.

where node >nul 2>nul
if errorlevel 1 goto NO_NODE
where cargo >nul 2>nul
if errorlevel 1 goto NO_CARGO

if exist "node_modules" goto HAS_DEPS
echo [1/2] Installing frontend dependencies (first run only, ~1 min)...
call npm install --no-audit --no-fund
if errorlevel 1 goto NPM_FAIL

:HAS_DEPS
echo [2/2] Starting Tauri dev window...
echo       Keep this console window open.
echo.
call npm run tauri:dev
if errorlevel 1 goto DEV_FAIL
goto END

:NO_NODE
echo [ERROR] Node.js not found. Install Node 18+ : https://nodejs.org
goto FAIL

:NO_CARGO
echo [ERROR] Rust/Cargo not found. Install : https://rustup.rs
echo         then make sure %USERPROFILE%\.cargo\bin is on PATH.
goto FAIL

:NPM_FAIL
echo [ERROR] npm install failed. Check network / registry.
goto FAIL

:DEV_FAIL
echo.
echo [ERROR] Dev mode failed. See compiler output above.
goto FAIL

:FAIL
echo.
pause
exit /b 1

:END
endlocal
exit /b 0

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
