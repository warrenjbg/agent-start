# Agent Start in Rust: port plan

Status: proposal, 2026-12-15. Nothing here is decided until the owner signs off on Phase 0's result.

## Why

The current app (Python 3.14 + CustomTkinter, frozen with PyInstaller) works and is well tested, but:

| | Today (v1.15 branch, measured) | Target (Rust + Slint) |
|---|---|---|
| Installer | ~19 MB | ≤ 6 MB |
| Installed size | ~52 MB | ≤ 10 MB |
| RAM while running | ~115 MB | ≤ 40 MB |
| UI | CPU-drawn, a canvas per widget, no double buffering: lag and a black flash when the window grows | GPU-drawn, double-buffered: no flash, smooth resize |

The app's own work (polling, process scans) is cheap; the cost is the Python runtime and the UI toolkit. A Rust
build removes both.

## What we are porting

About 29,600 lines of Python in 62 modules, and 56 test suites with about 7,300 checks (5,553 headless,
1,733 in the window suites). The checks are the most valuable part: they encode every safety rule of
`AGENTS.md`. **The Python app stays the reference implementation until the Rust app passes the same checks.**

## Guiding rules

1. **AGENTS.md applies unchanged.** Every rule maps to a Rust mechanism (table below); a module that touches a
   protected concern is a protected module, with the same stronger-reviewer rule.
2. **No big bang.** Each phase ships something usable or provable, and the Python app keeps working throughout.
3. **Parity by evidence, not by reading.** For every ported pure function, the same inputs go through Python and
   Rust and the outputs are compared (golden files generated from the Python code).
4. **Port the tests with the code,** in the same change. A Rust module without its ported checks is not done.
5. **Side effects behind one trait.** All process, file, registry and network access goes through a `System` trait,
   so tests run against fakes exactly as the Python suites do. Nothing in a test touches the real engine, the real
   data folder or a real process.

## Technology choices

| Need | Choice | Why |
|---|---|---|
| UI | **Slint** | Native-looking, GPU-rendered, small binary, declarative `.slint` files (designs can be iterated without recompiling logic). egui is the fallback: faster to build, more "tool" looking. Not Tauri: WebView2 costs ~100 MB RAM. |
| Windows APIs | `windows` (windows-rs) | Process table (`NtQuerySystemInformation`), `OpenProcess` / `GetProcessTimes` / `TerminateProcess`, tray (`Shell_NotifyIcon`), single-instance mutex, ACLs, known folders, registry, toasts (WinRT `ToastNotificationManager`). |
| HTTP | `ureq` + `rustls` | Small, blocking, no async runtime; redirects handled by hand (as today). |
| Signatures | `ed25519-dalek` + `sha2` + a small hand-written SSHSIG parser | Mirrors `update_sig.py` exactly (strict canonical parse, Ed25519 only). |
| JSON / config | `serde` + `serde_json` | `config.json` / `state.json` / `usage.json` stay byte-compatible. |
| GPU | `nvml-wrapper` (loads `nvml.dll` at run time) | Same behaviour as `pynvml`: absent NVIDIA means degrade, not fail. |
| Logging | `log` + a small file logger | Same `controller.log` format, so support habits carry over. |
| Installer | **Inno Setup stays** (`installer/AgentStart.iss`) | Proven, per-user, signed releases unchanged. |

Dependency rule (AGENTS.md "do not add a dependency"): this list is the whole set; each crate is pinned in
`Cargo.lock`, checked by `cargo deny` (licenses, advisories, duplicates) and `cargo audit` in CI.

## How the AGENTS.md rules carry over

| Rule | Python today | Rust |
|---|---|---|
| 1. Never contact a running engine from a test | Fake servers on spare ports | Same fakes (Rust test servers on port 0); `System` trait fakes for everything else |
| 2. Never start/stop the user's engine in tests | `tasklist` check before suites | Same check in `xtask test`; tests only ever see fake processes |
| 3. Tests never touch the real data folder | `AGENT_START_HOME` | Same variable; the data-dir function panics in test builds if it resolves to `%APPDATA%\AgentStart` |
| 4. Kill only by proven identity | psutil `(pid, create_time)` | A `ProcessIdentity { pid, create_time }` type is the only thing a kill accepts. Kill = `OpenProcess` → `GetProcessTimes` on **that handle** → compare → `TerminateProcess` on **the same handle**. This closes the small pid-reuse window psutil leaves (review finding 8). No `taskkill`, no tree kill by name. |
| 5. Delete/overwrite only what the app made or the user confirmed | sidecar + file identity, `model_files.delete` | Same design; an `OwnedPart` type can only be created by the create-with-O_EXCL path, and deletion of a user file only through `model_files::delete(confirmed: ConfirmedPick)` |
| 6. Text never becomes a command | argv lists, `.bat` parsed not run | `std::process::Command` with explicit args only; a clippy/CI grep forbids `cmd /c`, `powershell` and shell strings. Toasts move from PowerShell to the native WinRT API, which removes that risk entirely. |
| 7. Never read keys or secrets | review | Same; release keys stay outside the repo |
| 8. Nothing installed, pushed, signed without the owner | review | Same; CI never signs |

## Phases

Pace: the owner built the Python app from scratch with Claude in about a week, and a port has the behaviour, the
spec and ~7,300 checks already in hand, so the *writing* is days, not months. What does not compress is the
*checking*: an independent review of every protected module and the owner's own use on the real PC. Those run
alongside the writing, at the owner's pace. The spike (Phase 0) is the real measure; the phases below are ordered
by risk, not sized by calendar.

### Phase 0 – Spike and go/no-go

- A Slint main window that copies the v1.15 layout (status badge, primary button, memory bar, three graphs, RAM list)
  with fake data, plus the tray icon.
- Measure on the owner's PC: installer size, RAM, expand/collapse smoothness, DPI scaling at 100/150 %.
- **Gate:** the owner confirms it feels right and the numbers meet the targets. If not, stop: the fallback is the
  Qt UI swap (keeps all Python logic) or staying on CustomTkinter with a one-canvas stats area.

### Phase 1 – Pure logic, no side effects

Port the modules that only compute, each with its suite and a golden-file parity test against Python:
`launcher_bat` (parser only), `ram_plan`, `fit_check`, `load_progress`, `engine_log`, `text_util`, `metrics_store`
(parsing and context estimate), `usage_history` (format), the `decide()` halves of `mem_watch`, `idle_watch`,
`resume_watch`, `fit_watch`, and `config_store` (read/write/update, byte-compatible files).

- **Gate:** every ported suite passes; golden parity is 100 % on the recorded inputs, including the engine log
  fixtures in `tests/fixtures/engine_logs`.

### Phase 2 – Read-only system access

Process table (the `NtQuerySystemInformation` layout, including `WorkingSetPrivateSize` at offset 8), `detector`
scanning (no closing), `vram_sampler`, `strata_finder` / `llama_finder` (including the trust checks: owner, DACL,
venv `home`), `ram_breakdown`, engine identity checks (`verified_by_process`, `owns_child`, `wide_dir`).

- **Gate:** the Rust scanner and the Python scanner produce the same app list on the owner's PC (a read-only
  comparison tool, run with the engine off).

### Phase 3 – The new window drives the old core (optional but recommended)

Run the Python core headless and let the Rust window control it over a local named pipe (JSON messages: state,
metrics, commands). The owner gets the smooth, small-RAM window early, while every side effect still goes through
the tested Python code. The installer is temporarily *bigger* (both runtimes); this phase is about de-risking,
not size.

- **Gate:** the window suites' scenarios (`test_ui_smoke`, `test_busy_switch`, `test_e2e_fake`, …) are re-expressed
  as Rust UI tests against a fake core and pass.

### Phase 4 – Side effects, one protected module at a time

Order: lowest blast radius first.

Preconditions from the Phase 2 review (must be closed before ANY close/stop path lands):
- port the engines' sweep protection (`Strata.protects_process` with its `wide_dir` / `identity_prefix` guard, and
  `LlamaCpp.protects_process`) and wire it into the detector, plus the engine's provider pids (`extra_hard_pids`)
  and the released set; today the Rust detector only knows the built-in Strata mark;
- command lines are now split like `CommandLineToArgvW` (`core::cmdline`); keep every argv rule on that splitter.

1. `toasts` (native WinRT), `autostart` (registry), `alias_controller` / `hermes_alias`
2. `hf_download` + `model_files` + `folder_flow` (file ownership, resume, delete)
3. `updater` + `update_sig` + `update_controller` (download, verify, launch the installer)
4. `server_manager` + `engines/*` (start, adopt, stop, the identity checks)
5. `detector` closing + `reopen`
6. The acting watchers: `game_watch`, `mem_watch`, `watch_controller`, `idle_watch`

Each module: port the code and its suite together, then review by a second, stronger reviewer, line by line, as
AGENTS.md requires. Then switch that responsibility over from the Python core.

- **Gate per module:** its ported suite passes; a mutation check (break one line, watch a check fail) for every
  safety check; independent review signed off.

### Phase 5 – Parity, dogfood, release

- The Python core is removed; the Rust app runs alone.
- Two weeks of daily use by the owner on the real PC, logs compared against the Python app's for the same actions.
- Signed release through the existing pipeline (`tools/sign_release.py`, Inno Setup), with the update path from the
  last Python version tested: the Rust app must read the existing `config.json`, `state.json` and `usage.json`.

**Total:** a few days of writing at the owner's pace; the checking (per-module review, real-PC use, dogfooding)
sets the real end date.

## Repository layout

```
agent-start/              (new top-level Cargo workspace beside the Python code until Phase 5)
  crates/core/            pure logic (Phase 1), no Windows calls
  crates/system/          the System trait + the real Windows implementation + fakes
  crates/app/             wiring, controllers, the tray
  ui/                     .slint files
  xtask/                  build, test (with the engine check), golden-file generation from Python
```

## Risks

- **Re-introducing fixed bugs.** Mitigation: the ported checks, golden parity, per-module review.
- **Slint/egui limits** (tray, DPI, accessibility). Mitigation: Phase 0 spike before any commitment.
- **Two codebases during the port.** Mitigation: freeze features on the Python app after Phase 0; only fixes.
- **Hidden-desktop UI testing.** The Python window suites run on a hidden desktop; Slint's test backend runs without
  a window at all, which is better, but the screenshot review step needs a new tool.

## Decisions the owner makes

1. After Phase 0: go to Rust, swap to Qt instead, or stay on CustomTkinter.
2. Whether to do Phase 3 (the hybrid), or port straight through.
3. Slint (polished) or egui (faster to build).
