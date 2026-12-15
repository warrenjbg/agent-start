# Releasing the Rust build

What the owner does to sign and publish the first Rust release. Nothing here is done by a model: building is
safe to automate, signing and publishing are not (AGENTS.md rules 7 and 8).

## Before the first Rust release (app-code gaps, not done yet)

These are in the Rust app, not in the build. The installer works without them, but a user would notice:

1. **Single instance.** The Rust app takes no named mutex. The installer waits on `AgentStart.Singleton` (its only
   close-app mechanism, `AppMutex`) and so cannot see a running Rust app: a manual reinstall while it runs ends in
   Inno's "file in use, Retry / Cancel" prompt, and a second start opens a second copy. Fix: create the mutex
   `AgentStart.Singleton` at start, and release it just before the updater starts the installer, as the Python
   app does (`release_singleton`).
2. **`agentstart://`.** The installer still registers it (pointing at `AgentStart.exe "%1"`), but the Rust app
   ignores the argument, so a click on a toast the Python app left behind starts a second copy. With item 1, the
   second copy should hand the URL to the running one (or just exit).
3. **`--tray`.** "Start with Windows" runs `"...\AgentStart.exe" --tray`; the Rust app does not read `--tray`.
4. **`autostart::refresh`** exists but is not called at start. The installer keeps the exe name `AgentStart.exe`, so
   the Run value the Python app wrote stays valid; refresh only matters if the folder ever moves.
5. **No version resource or icon in the exe.** Shortcuts, Apps and the protocol use `app.ico` installed next to it.

## Build

```powershell
.\build_rust.bat
```

It runs the release-key guard (`tools\check_release_keys.py`) and `tools\check_rust_keys.py` (the keys compiled
into the Rust app are `update_sig.PUBLIC_KEYS`), `tools\sync_version.py` (version from `version.py`), the
`update_sig` tests, `cargo build --release --locked` with the VC++ runtime linked in, and Inno Setup on
`installer\AgentStartRust.iss`. Output: `dist\rust\AgentStart-Setup-<version>.exe` (in `dist\rust`, so it never
overwrites the Python installer of the same version in `dist`). `build.bat` still builds the Python app.

Build only from a clean, committed tree (`git status` empty): the build takes whatever is in the working folder.

## Release

1. Bump `version.py` (higher than the last Python release, 1.13.1), commit, then build as above.
2. Try the installer on a PC (or a VM) that has the Python version installed: settings, pins, usage history and
   "Start with Windows" must carry over (the automated part of this is
   `agent-start\crates\system\tests\upgrade_from_python.rs`).
3. Sign it as for every release:
   ```powershell
   .venv\Scripts\python.exe tools\sign_release.py dist\rust\AgentStart-Setup-X.Y.Z.exe --key PATH\TO\release_primary
   ```
4. Publish a GitHub release tagged `vX.Y.Z` with `AgentStart-Setup-X.Y.Z.exe` and its `.sig`. Installed Python
   versions update to it through their in-app updater (same AppId, same folder, same installer name).
