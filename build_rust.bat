@echo off
rem Build the Rust Agent Start (agent-start\, release profile) and its per-user installer (Inno Setup 6).
rem build.bat still builds the Python app until the Python core is removed (docs\rust-port-plan.md, Phase 5); this
rem file is its sibling so either release can be built from the same tree. The installer is the same product (same
rem AppId, folder, data folder, autostart entry, agentstart:// protocol and installer name), so the in-app updater
rem and tools\sign_release.py treat it like any other release.
setlocal
cd /d "%~dp0"
set PY=.venv\Scripts\python.exe
set "ISCC=%LOCALAPPDATA%\Programs\Inno Setup 6\ISCC.exe"
rem machine-wide Inno Setup install (winget run elevated) lives under Program Files (x86)
if not exist "%ISCC%" set "ISCC=%ProgramFiles(x86)%\Inno Setup 6\ISCC.exe"
rem A target folder of the build's own: agent-start\target\release may hold the exe someone is running. A
rem CARGO_TARGET_DIR set by the caller is kept.
if not defined CARGO_TARGET_DIR set "CARGO_TARGET_DIR=%~dp0build\rust-target"
rem The VC++ runtime is linked in (a fresh Windows may lack VCRUNTIME140.dll; the Python build carried its own).
set "RUSTFLAGS=-C target-feature=+crt-static"
set "OUT=dist\AgentStartRust"

if not exist "%PY%" (echo Project venv not found: %PY% & goto :fail)
where cargo >nul 2>nul || (echo cargo not found on PATH & goto :fail)

rem a release is never built without release keys (AGENTSTART_ALLOW_UNSIGNED_BUILD=1 for a test build)
"%PY%" tools\check_release_keys.py || goto :fail
echo [1/5] version (version.py is the single source; crates\app\build.rs reads it too)
rem write the generated files first, so a failure stops the build (for /f below hides the exit code)
"%PY%" tools\sync_version.py || goto :fail
set VER=
for /f "usebackq delims=" %%v in (`"%PY%" tools\sync_version.py --print`) do set VER=%%v
if not defined VER goto :fail
echo       %VER%
echo [2/5] release keys: the Rust app's keys are the ones the Python guard just checked
rem the golden file the Rust key test compares with lists update_sig.PUBLIC_KEYS; then that pure test (nothing is
rem started or contacted)
"%PY%" tools\check_rust_keys.py || goto :fail
cargo test --manifest-path agent-start\Cargo.toml --release --locked -p agent-start-core --lib -q update_sig || goto :fail
echo [3/5] cargo build --release
set "AGENT_START_REQUIRE_RC=1"
cargo build --manifest-path agent-start\Cargo.toml --release --locked -p agent-start || goto :fail
echo [4/5] stage %OUT%
rem The exe is not started here (the Python build's --selftest has no Rust twin yet, and a second copy of the app
rem would watch the same PC as the one in use); cargo test covers it.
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
