@echo off
rem Build Agent Start (agent-start\, release profile) and its per-user installer (Inno Setup 6).
setlocal
cd /d "%~dp0"
set "ISCC=%LOCALAPPDATA%\Programs\Inno Setup 6\ISCC.exe"
rem machine-wide Inno Setup install (winget run elevated) lives under Program Files (x86)
if not exist "%ISCC%" set "ISCC=%ProgramFiles(x86)%\Inno Setup 6\ISCC.exe"
rem A target folder of the build's own: agent-start\target\release may hold the exe someone is running. A
rem CARGO_TARGET_DIR set by the caller is kept.
if not defined CARGO_TARGET_DIR set "CARGO_TARGET_DIR=%~dp0build\rust-target"
rem The VC++ runtime is linked in (a fresh Windows may lack VCRUNTIME140.dll).
set "RUSTFLAGS=-C target-feature=+crt-static"
set "OUT=dist\AgentStartRust"

where cargo >nul 2>nul || (echo cargo not found on PATH & goto :fail)

rem a release is never built without release keys (AGENTSTART_ALLOW_UNSIGNED_BUILD=1 for a test build)
cargo run --manifest-path agent-start\Cargo.toml --locked -p xtask -q -- check-release-keys || goto :fail
echo [1/5] version (agent-start\Cargo.toml is the single source)
rem write installer\version.iss first, so a failure stops the build (for /f below hides the exit code)
cargo run --manifest-path agent-start\Cargo.toml --locked -p xtask -q -- sync-version || goto :fail
set VER=
for /f "usebackq delims=" %%v in (`cargo run --manifest-path agent-start\Cargo.toml --locked -p xtask -q -- sync-version --print`) do set VER=%%v
if not defined VER goto :fail
echo       %VER%
echo [2/5] release keys: update_sig tests
cargo test --manifest-path agent-start\Cargo.toml --release --locked -p agent-start-core --lib -q update_sig || goto :fail
echo [3/5] cargo build --release
set "AGENT_START_REQUIRE_RC=1"
cargo build --manifest-path agent-start\Cargo.toml --release --locked -p agent-start || goto :fail
echo [4/5] stage %OUT%
if exist "%OUT%" rmdir /s /q "%OUT%" || goto :fail
mkdir "%OUT%" || goto :fail
copy /y "%CARGO_TARGET_DIR%\release\agent-start.exe" "%OUT%\agent-start.exe" >nul || goto :fail
rem kept beside the exe for shortcuts, Apps and the protocol (the exe also embeds its own icon and version resource via build.rs)
copy /y assets\app.ico "%OUT%\app.ico" >nul || goto :fail
echo [5/5] installer
if not exist "%ISCC%" (echo Inno Setup not found at "%ISCC%" & goto :fail)
"%ISCC%" /Q installer\AgentStartRust.iss || goto :fail
echo.
echo Done:
echo   %OUT%\agent-start.exe
echo   dist\rust\AgentStart-Setup-%VER%.exe
exit /b 0
:fail
echo BUILD FAILED
exit /b 1
