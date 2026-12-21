# Working on Agent Start

For anyone changing this code, person or model. Read this before the first edit. `README.md` says what the app
does; `SPEC.md` holds the interface contracts; this file holds the rules that keep a change from hurting the PC it
runs on.

Agent Start is a Windows 11 tray app. It starts and stops a local model server (Strata or llama.cpp), can close apps
to free memory, and updates itself. It runs on the same PC as the user's work, so a bug here can end the wrong
process or install the wrong file.

There are two versions of it in this repository:

- **The Rust app** in `agent-start\` (branch `rust-port`): the one being developed. Slint UI drawn by the software
  renderer (no GPU memory), one small exe. `docs\rust-port-plan.md` says how the port was done, `docs\design.md`
  how the window looks, `docs\release-rust.md` how it is released.
- **The Python app** in the repository root (CustomTkinter): the released version until the Rust app replaces it.
  Its code is also the reference the Rust app's golden tests compare against, so it stays until those tests have
  their recorded answers of their own.

The rules below hold for both.

If a `LOCAL-NOTES.md` file sits next to this one, read it too: it is the owner's machine-local pointer to their
own project notes (status, decisions, design preferences) and is kept out of git.

## Rules that are never broken

1. **Never contact a running engine from a test, a tool or a script.** No request to the engine's port
   (`127.0.0.1:8080`, `127.0.0.1:9931` or whatever the config names). Tests use fake servers on spare ports
   (`127.0.0.1:0`). Whether an engine runs is read from the process table only.
2. **Never start, stop or kill the user's engine or apps.** Before running any suite, check that no `strata.exe`
   or `llama-server.exe` is running (`tasklist /FI "IMAGENAME eq llama-server.exe" /NH`). If one is, ask first: the
   installed app watches every process on the PC and can react to what a test starts.
3. **Tests never touch the real data folder.** Every suite sets `AGENT_START_HOME` to a temporary folder before
   any app code runs. Never read or write `%APPDATA%\AgentStart` from a test.
4. **A process is only ended when its identity is proven.** Never "whatever listens on the port", never by name
   alone, never `taskkill`, `os.kill` or `/T`. Targets are (pid, create time) pairs from the scan the user saw.
5. **A file is only deleted or overwritten when the app made it, or when the user picked that one file and
   confirmed.** In folders the user also uses (a models folder, Downloads) the app marks its own partial files
   first; a file the user picked and confirmed is deleted through `model_files` delete and nowhere else.
6. **Text from files, the network or window titles never becomes part of a command.** Process arguments are
   lists, never a shell string; a launcher `.bat` is parsed, never run.
7. **Private keys and secrets are never read or printed.** That covers the release keys, the `api_key` in a
   config file and anything in `.env` files. A model never types or receives a passphrase.
8. **Nothing is installed, pushed, published or signed without the owner saying so.** No new dependency either:
   Python's are pinned in `requirements.txt` and `requirements-dev.txt`, Rust's in `agent-start\Cargo.lock`. Ask.

The user's own tools are outside this repository and are theirs: the Strata install, its launchers and run configs,
Hermes and its `config.yaml`. The app reads them and, where a feature says so, changes them through their own
commands (Hermes) or not at all. A test never runs them.

## Files that need a stronger reviewer

A change to one of these is read line by line by a second, stronger reviewer before it is merged, whoever wrote it.
`tools\protected_changes.py` lists the ones a branch touches (`.venv\Scripts\python.exe tools\protected_changes.py`);
`tests\test_protected_changes.py` keeps this table and the tool's list the same. The Rust rows are the same
concerns in their Rust homes: a file whose name is on the list is protected in every crate that has one.

| File | Why |
|---|---|
| `detector.py` | decides which processes may be closed, and closes them |
| `server_manager.py` | starts the engine and decides which process is the engine before stopping it |
| `engines/*.py` | each engine's identity check for the stop path, and its launch plan |
| `launcher_bat.py` | reads a launcher file the user picked; it must be parsed, never run |
| `reopen.py` | starts apps again after a turn off |
| `mem_watch.py` | acts by itself when memory runs low |
| `game_watch.py` | acts by itself when a game starts or closes |
| `idle_watch.py` | turns the engine off by itself |
| `watch_controller.py` | carries out what the watchers decide |
| `updater.py` | downloads and starts an installer |
| `update_sig.py` | decides whether a release is signed by the publisher |
| `update_controller.py` | drives the in-app update |
| `hf_download.py` | writes, resumes and deletes files in a folder the user also uses |
| `model_files.py` | deletes model files the user picked |
| `folder_flow.py` | decides which file is handed to model_files.delete, and when |
| `hermes_alias.py` | the one place that runs hermes.exe and changes its configuration |
| `toasts.py` | passes text to PowerShell |
| `tools/sign_release.py` | signs a release |
| `tools/check_release_keys.py` | the build's guard against shipping without release keys |
| `build.bat` | builds what users install |
| `installer/*.iss` | what the installer does on a user's PC |
| `.github/workflows/*` | what runs on every push |
| `agent-start/crates/*/detector.rs` | decides which processes may be closed |
| `agent-start/crates/system/src/scan.rs` | reads the process table, exe paths, command lines, windows and GPU memory for the detector |
| `agent-start/crates/*/sweep.rs` | closes apps before a start and starts them again after a turn off |
| `agent-start/crates/*/server_manager.rs` | starts the engine and decides which process is the engine before stopping it |
| `agent-start/crates/core/src/engines/*.rs` | each engine's identity check for the stop path, and its launch plan |
| `agent-start/crates/system/src/engine_sys.rs` | starts the engine's processes and ends them |
| `agent-start/crates/app/src/engine_ctl.rs` | carries out turn on, turn off, switch, reopen and exit |
| `agent-start/crates/app/src/engine_ctl/flow.rs` | decides when a stop or switch may go ahead while the engine is busy |
| `agent-start/crates/app/src/engine_ctl/crash.rs` | decides whether the engine is started again after it stopped by itself |
| `agent-start/crates/*/launcher_bat.rs` | reads a launcher file the user picked; it must be parsed, never run |
| `agent-start/crates/*/mem_watch.rs` | acts by itself when memory runs low |
| `agent-start/crates/*/game_watch.rs` | acts by itself when a game starts or closes |
| `agent-start/crates/*/idle_watch.rs` | turns the engine off by itself |
| `agent-start/crates/*/watch_controller.rs` | carries out what the watchers decide |
| `agent-start/crates/*/updater.rs` | downloads and starts an installer |
| `agent-start/crates/*/update_sig.rs` | decides whether a release is signed by the publisher |
| `agent-start/crates/*/update_controller.rs` | drives the in-app update |
| `agent-start/crates/app/src/update_ctl.rs` | hands the app over to the installer |
| `agent-start/crates/system/src/singleton.rs` | lets the installer replace the running app |
| `agent-start/crates/*/hf_download.rs` | writes, resumes and deletes files in a folder the user also uses |
| `agent-start/crates/*/model_files.rs` | deletes model files the user picked |
| `agent-start/crates/*/folder_flow.rs` | decides which file is handed to the model files delete, and when |
| `agent-start/crates/*/strata_delete.rs` | decides which files of a Strata launcher may be deleted |
| `agent-start/crates/*/hermes_alias.rs` | decides what is written to Hermes' configuration |
| `agent-start/crates/system/src/hermes.rs` | the one place that runs hermes.exe |
| `agent-start/crates/system/src/hermes_link.rs` | holds a Hermes ticket and talks to Hermes' gateway |
| `agent-start/crates/*/hermes_ctx.rs` | decides what is sent to Hermes' gateway and judges the ticket |
| `agent-start/crates/*/fit_check.rs` | decides whether a GPU-fit tool may run, and with what arguments |
| `agent-start/crates/system/src/fit_run.rs` | runs the GPU-fit tool |
| `agent-start/crates/*/basalt_plan.rs` | decides what Basalt's planner is asked, and reads its answer |
| `agent-start/crates/core/src/basalt_launch.rs` | builds and edits Basalt's launch command line |
| `agent-start/crates/system/src/job.rs` | ends a planner and every process it started |
| `agent-start/crates/app/src/fit_ctl.rs` | decides when Check fit may run a planner |
| `agent-start/crates/*/strata_trust.rs` | decides whether a Strata install nobody picked may be offered |
| `agent-start/crates/system/src/strata_finder.rs` | reads what the Strata trust rules judge |
| `agent-start/crates/*/toasts.rs` | builds and shows notifications whose buttons act |
| `agent-start/crates/system/src/open_log.rs` | opens a file in another program |
| `agent-start/crates/system/src/autostart.rs` | makes the app start with Windows |
| `agent-start/crates/app/build.rs` | runs a program while the app is built |
| `build_rust.bat` | builds what users install of the Rust app |
| `tools/check_rust_keys.py` | the Rust build's guard against shipping without release keys |

If your task needs a change in one of them, make it, say so in your report, and do not merge it yourself.

## The Rust app (`agent-start\`)

### Layout

One Cargo workspace, three crates. Pick the crate by what the code does, not by where the Python module was.

- **core** (`crates\core`): the decisions, pure. No Windows call, no thread, no window; the same input always
  gives the same answer. Most modules are a port of the Python module of the same name and say so in their first
  line. Golden tests compare them with the Python code (see Commands).
- **system** (`crates\system`): everything that touches Windows: the process table, scans, starting and ending
  processes, files, the registry, notifications, the updater's download. Each piece sits behind a trait that the
  app and the tests use, so a test hands in a fake and nothing real happens. Almost all `unsafe` code lives here
  (Windows calls); keep it there and keep each `unsafe` block small with a comment that says why it is sound.
- **app** (`crates\app` and `ui\*.slint`): the window, the tray and the controllers that connect them.
  `main.rs` builds the window and wires it; `engine_ctl.rs` (with `engine_ctl\`) is the on/off state machine;
  `models_ctl.rs`, `picker_ctl.rs`, `settings_ctl.rs`, `update_ctl.rs` each own one window or flow; `shots.rs` draws
  the windows offscreen for review. `ui\theme.slint` holds the design tokens (`docs\design.md`).

Where a change goes:

- A new rule or calculation: `core`, with its unit tests in the same file or in `<module>\tests.rs`.
- A new thing read from or done to the PC: `system`, behind a trait, with a fake for the tests.
- What the window shows or how a click flows: `app`. Keep the logic out of `main.rs` and the `.slint` files: they
  call a controller, the controller calls `core`.
- `main.rs` and `engine_ctl.rs` are the largest files. Add to them only for wiring; anything with its own state
  goes into a module of its own.

### Commands

Run from `agent-start\`. Share one target folder between every checkout and session on this PC: a target folder
per worktree has filled the disk before.

```bat
cargo test --workspace --target-dir %TEMP%\agent-start-target
cargo clippy --workspace --all-targets --target-dir %TEMP%\agent-start-target
cargo build --release -p agent-start --target-dir %TEMP%\agent-start-target
set "AGENT_START_SHOT_DIR=%TEMP%\shots"
cargo test -p agent-start window_pictures --target-dir %TEMP%\agent-start-target -- --ignored
```

From the repository root:

```bat
.venv\Scripts\python.exe agent-start\xtask\golden.py
.venv\Scripts\python.exe agent-start\xtask\golden.py ram_plan
.venv\Scripts\python.exe agent-start\xtask\upgrade_fixtures.py --check
build_rust.bat
```

- `cargo test --workspace` runs every Rust test. The tests set `AGENT_START_HOME` themselves and use fake servers
  and fake processes. `crates\system\tests\e2e_fake_strata.rs` starts a fake engine process of its own and refuses
  to run while a real `strata.exe` or `llama-server.exe` is running; check the process table first anyway (rule 2).
- `window_pictures` draws every window and state, in both themes, into `AGENT_START_SHOT_DIR` without opening a
  window. Look at the pictures of every window you changed.
- `xtask\golden.py` runs the Python modules on recorded inputs and writes `crates\core\tests\golden\*.json`; the
  Rust tests compare with them. Regenerate only when the Python behaviour changed on purpose, and say so.
- `xtask\upgrade_fixtures.py --check` checks the files that prove the Rust app reads what the Python app wrote.
- After an update of Basalt, Strata or llama.cpp, check that Models > Check fit still reads them: the steps are in
  "Keeping Check fit up to date" in the vault's `Agent Start - Maintainability` note (`LOCAL-NOTES.md` points to it).
- `build_rust.bat` builds the release exe and its installer. It is protected and it is the owner's to run for a
  release (`docs\release-rust.md`).
- Do not run the built exe as the user's tray copy, and do not replace the exe the user is running
  (`agent-start\target\release\agent-start.exe`) unless the owner asked and no engine is running.

### How to change things

- **One thing per commit,** with a message that says what changed for the user.
- **A change is done when** `cargo test --workspace` passes, `cargo clippy` shows no new warning, and you have
  looked at the pictures of every window you touched. A change to a protected file also needs its reviewer.
- **A test that fails is information.** Fix the code, or, when the behaviour was changed on purpose, change the
  expectation and say so. Never loosen a check to make it pass, and never delete one.
- **A new check that passes on its first run proves little.** Break the code in one line and watch the test fail
  (a "break-one-line" check); do it for every safety check you add.
- **Anything that can start a process goes through a trait** in `system`, and its test uses a recorder in place of
  the real call.
- **The UI thread never waits.** Work that can block (a scan, a file read, a download, a process start) runs on a
  worker thread and hands its result back to the window through the event loop. Never block the Slint thread.
- **Keep it light.** The app runs next to models that need every GB: no GPU rendering, no polling faster than the
  current ticks, no new background thread where an existing tick will do. Measure the release build's memory
  (hidden and with the window open) when a change could raise it, and report the numbers.
- **Reading another program's log is fragile.** Strata's log lines change between versions. When the app reads
  one, test with a real (trimmed) log from that version, and when a line is not recognised, show "unknown" rather
  than a guess.
- **Line endings:** the Rust and Slint files use LF; stay within 120 columns. `cargo fmt` is not enforced on the
  existing files: do not reformat code you did not change.
- **Version:** `version.py` is the only place; `crates\app\build.rs` reads it for the Rust app and
  `tools\sync_version.py` writes the rest. Do not change it unless asked.

## The Python app (repository root)

Bug fixes only, until the Rust app replaces it; each fix also goes into the Rust app (or says why not).

```bat
.venv\Scripts\python.exe -m ruff check .
.venv\Scripts\python.exe -m mypy
.venv\Scripts\python.exe tools\run_tests.py --ci
.venv\Scripts\python.exe tools\run_tests.py --advisory
.venv\Scripts\python.exe tools\run_tests.py test_stats test_updater
.venv\Scripts\python.exe tools\run_hidden.py
.venv\Scripts\python.exe tools\run_hidden.py test_history_dialog
.venv\Scripts\python.exe tools\protected_changes.py
```

- `run_tests.py --ci` runs the suites that need no window; set `AGENTSTART_TEST_OFFLINE=1` and
  `AGENTSTART_TEST_NO_INNO=1` first, as CI does.
- `run_hidden.py` runs the window suites on a separate, hidden Windows desktop. Always use it for a window suite:
  run directly, those suites open real windows and take the keyboard.
- Each `tests\test_*.py` is a plain script that prints `[PASS]` / `[FAIL]` lines and exits 0 when all passed. There
  is no pytest.
- A change is done when ruff and mypy are clean, the headless suites pass, every window suite that covers a window
  you touched passes, and you have looked at the saved pictures (`tests\ui_hidden_*.png`) of those windows.
- **Find the module first.** Most features live in their own file with their own suite (`idle_watch.py` and
  `tests\test_idle_watch.py`, `hf_download.py` and `tests\test_hf_download.py`, …). Open that pair, not `main.py`.
- **The app window is one class in several files:** `main.py` (start-up, the on/off state machine, wiring),
  `main_view.py` (building and redrawing the window), `main_tray.py` (the app's side of the tray icon),
  `app_workers.py` (worker-thread functions, no Tk), `metrics_worker.py` (the polling thread), the controllers
  (`alias_controller.py`, `watch_controller.py`, `update_controller.py`) and the shared `app_consts.py` and
  `text_util.py`. A controller reads the app only through its host. None of these modules may import `main`.
- **A constant lives in the module whose code reads it;** to change one in a test, set it on its home module.
  `tests\test_split_layout.py` fails when a test sets one on `main`.
- **Anything that can start a process gets its test switch in the same change:** an attribute that is off for the
  stub-built app the tests use, and a recorder in place of the real call.
- **Tk is single-threaded.** No Tk call from a worker thread: workers hand results to the window with
  `self.post(...)`. Never close a window in the first 0.4 s after it opened.
- **Keep each file's line endings** (most are CRLF) and stay within 120 columns.

## What to put in your report

What changed and why; the exact commands you ran with their results; what you did not run; every protected file
you touched; anything you were unsure about. A report that says "all tests pass" without the command output is
not accepted.
