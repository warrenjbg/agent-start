# Agent Start

A small Windows 11 tray app that turns a local LLM engine on and off ([Strata](https://github.com/Niko1221/Strata)
or llama.cpp's `llama-server`) and makes sure the model gets the RAM it needs.

![Agent Start 2.0](docs/screenshot-rust.png)

**Version 2.0 is a rewrite in Rust.** Most of the app was rebuilt so it gets out of the model's way:

- **About 6 MB of memory while it sits in the tray and no video memory at all.** The window is drawn on the CPU
  (Slint's software renderer), so every GB of VRAM stays with the model.
- **One small exe** (about 14 MB) with no Python runtime.
- **A new, calmer window:** one view per tab (Overview, Models, History, Settings), light and dark themes, and
  stats you can arrange.

Your settings, pinned stats, usage history and "Start with Windows" carry over from 1.x.

## What it does

- **Turn on.** It shows whether the model fits in RAM. The Memory bar draws the model next to your apps and free
  RAM, and turns amber when it would be short or read from the SSD. If the model fits, it starts straight away.
  If it doesn't fit (or you ask it to always ask), it lists the apps and games it can close, with nothing closed
  without your OK. Then it starts the engine from your launcher and shows the load progress.
- **While serving.** It shows memory, video memory and the context in use, as bars with a legend. With Hermes it
  can show the context broken down by category, read from Hermes' own gateway. It also shows generating and
  prompt-reading speed. Pin the stats you care about, drag them into any order, and fold the rest away.
- **Turn off.** It stops only the engine's own processes and reopens the apps it closed.
- **Watches for you (optional).** It can turn the engine off when a game starts, when memory runs low, or when the
  model sits idle, and offer to turn it back on afterwards. If the engine crashes, it can restart it once.
- **Models.** It lists your models or Strata launchers, switches between them, downloads `.gguf` files from
  Hugging Face (several at once, resumable), and deletes the ones you pick.
- **History.** It keeps a local usage history by day: tokens, requests, time served, speed and GPU energy.
- **Tray.** Closing the window keeps the app in the tray. The icon shows the state, and right-click gives Turn
  on/off and Switch model.
- **Updates.** New versions are offered in the app and installed in one click. Each installer is checked against
  the publisher's signature before it runs.

Requires Windows 10/11 x64 and Strata or llama.cpp's `llama-server`. Not affiliated with the Strata, llama.cpp or
Hermes projects.

## Install

Download `AgentStart-Setup-<version>.exe` from [Releases](../../releases) and run it. It installs for your user
only (no admin prompt) to `%LOCALAPPDATA%\Programs\Agent Start`, with a Start-menu shortcut and an uninstaller.
The exe has no Windows code signature, so SmartScreen may ask once: *More info → Run anyway*. 1.x installs update
themselves to 2.0 from the app.

**First start.** The app looks for a Strata install in your usual folders. This is read-only and takes a few
seconds. Otherwise, pick your launcher in Settings → Engine. The app reads a `run-*.bat`; it never runs it.

## Settings at a glance

- **General.** Theme (System / Light / Dark), Start with Windows, Keep running in the tray, Tell me when a reply
  finishes.
- **Turning on.** Ask which apps to close before starting (off by default: it is skipped when the model clearly
  fits), protected apps that are never offered for closing, reopening apps after turning off, and restart after a
  crash.
- **Automatic actions.** What to do when a game starts, when memory runs low, when that app closes, and when the
  engine is idle. Also the programs that are not games.
- **Engine.** Launcher or `llama-server.exe`, models folder, port and arguments. While the model starts or stops,
  only this page waits.
- **Hermes.** Keep Hermes' default model in step with the running model, show Hermes' context breakdown, and the
  Hermes alias.
- **Updates and about.**

Data lives in `%APPDATA%\AgentStart` and nothing leaves your PC except the update check against this repository's
releases and the model downloads you start.

## Known limitations

- **VRAM per app is an estimate.** It comes from Windows' GPU memory counters, capped at the card's real use.
  NVIDIA only.
- **Strata's log lines change between versions.** When a line isn't recognised, the app shows "unknown" rather
  than a guess.
- **Only `run-*.bat` launchers that call Strata's server directly** are understood.
- **Windows only.**

## Build from source

The app is the Cargo workspace in `agent-start\`, in four crates:
- `core`: the decisions, pure logic.
- `system`: everything that touches Windows.
- `app`: the window and tray, with the Slint UI in `agent-start\ui`.
- `xtask`: build, version sync, release signing, and protected-file checks.

```bat
cd agent-start
cargo test --workspace
cargo build --release -p agent-start
```

`build_rust.bat` builds the installer (Inno Setup 6). `AGENTS.md` holds the rules for changing the code;
`docs\design.md` describes the window.

The retired 1.x Python app is archived on branch `archive/v1-python`.

## License

MIT, see [LICENSE](LICENSE).
