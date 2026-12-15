# Releasing the Rust build

What the owner does to sign and publish the first Rust release. Nothing here is done by a model: building is
safe to automate, signing and publishing are not (AGENTS.md rules 7 and 8).

## Before the first Rust release

Done in the app (`rust-port`):

- **Single instance.** The app takes the `AgentStart.Singleton` mutex at start, as the Python app does, so Setup's
  `AppMutex` sees it, and a second start brings the running window forward and exits.
- **In-app install.** Install downloads the signed installer, waits until nothing is starting, stopping or asking,
  releases the mutex, starts Setup with the Python app's arguments (`/WAITPID` = its own pid) and exits. If Setup
  does not start, it takes the mutex back and shows the error. The engine keeps running either way.
- **`agentstart://`.** A second start hands the link to the running copy, which acts only on its fixed actions
  (game off, resume on, not a game) for the alert that is showing; anything else just opens the window.
- **`--tray`.** "Start with Windows" starts it hidden in the tray.

Still open (a user would notice; nothing breaks):

1. **`autostart::refresh`** exists but is not called at start. The installer keeps the exe name `AgentStart.exe`, so
   the Run value the Python app wrote stays valid; refresh only matters if the folder ever moves.
2. **No version resource or icon in the exe.** Shortcuts, Apps and the protocol use `app.ico` installed next to it.
3. **The "Updated to X / did not install" note on the next start** is not ported: `update_pending` is written before
   Setup starts, but nothing reads it yet. Old downloaded installers are not cleaned up yet either.
4. **Try once by hand:** an in-app update from an installed Rust build to a newer signed one. The tests use a fake
   server and never start a real installer.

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
