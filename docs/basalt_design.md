# Basalt (NemoChonk fork) in Agent Start: recon and design note

Status: decided and implemented in the Rust app on branch `basalt-engine` (2026-12-18). Section 1 is the recon as
written before the decisions; section 4 records what was chosen and built. No engine was contacted.

## 1. Recon findings

### Which build is live
- HKCU Run `Agent Start` = `C:\Users\guest\AppData\Local\Programs\Agent Start\AgentStart.exe --tray`: the
  **Python 1.x** PyInstaller build (it has `_internal\`). Not running at the time of the check.
- No `strata`, `llama-server` or `basalt` process was running.
- The repo is on `rust-port`, where 2.0.0 (the Rust app) is committed but **not installed** on this PC.
  AGENTS.md says the Python app takes bug fixes only and new work goes to Rust. The brief says to target the
  live build. These disagree: see decision D1.

### How engines are chosen (Python)
- `engines/__init__.py`: `backend` in config.json picks an `Engine` subclass; every module in `engines/` is found
  by itself. Unknown `backend` falls back to `strata` with a log warning.
- `engine_profiles.py`: switching engines in Settings parks the old engine's launch keys under
  `engine_profiles[<id>]` and restores the new one's. Parked keys: launch_cmd, launch_cwd, launcher_bat,
  strata_dir, model_name, endpoint_url, port, api_key. **ready_timeout_s is not among them** (global).
- The live 1.x config already has 4 profiles (strata_swift_15, strata_qwen4_source, strata_qwen4_official,
  llama_cpp). Profiles are keyed freely, so a `basalt` entry fits without schema change.

### Strata-specific parts
| Concern | Where | Strata behaviour | Usable for Basalt? |
|---|---|---|---|
| Readiness | `StrataEngine.probe` | GET /health 200, `service=="strata"`, `loaded is True` | Same shape, but `service` is `"basalt"`: needs its own probe |
| Load nudge | `nudge_load` | POST /load after 15 s unloaded | Basalt loads at start unless `--lazy`; /load exists |
| Stop | `unload` | POST /unload (409 = busy), then end the process tree | **Basalt has the same POST /unload, 409 when busy** (`serve/handler.py` 593-600) |
| Identity | `is_strata_cmd` | python.exe that RUNS `serve\server.py` | No: Basalt's root is `basalt.exe serve`, its child is `python -m serve.server` (Strata's rule rejects `-m`, so no false match) |
| Launch | `plan_launch` | launch_cmd[0] must be python.exe | No: would refuse basalt.exe |
| `backend` gating | engines registry, Settings, Rust `engine_ctl.rs` | picks the engine | Needs a new id |

So a Strata *profile* cannot launch Basalt, and the llama.cpp engine cannot either (its identity requires
`llama-server.exe`). A new engine module is the only path that works without loosening an identity rule.

### Basalt fork facts (read from D:\basalt-nano\basalt-nemochonk-nano)
- `basalt.exe serve PACK [args]` (`src/program/cli/serve.cpp`): runs `basalt doctor` checks, `cd`s to the install
  root, then starts `<.venv>\python.exe -m serve.server --engine-bin <basalt.exe> ...` and **waits** for it. The
  child is placed in a **kill-on-close job** (`src/platform/process.cpp` 76-115): ending the root ends the server
  and the engine it starts.
- `GET /health` (`serve/handler.py` 495-515): 503 `{"status":"starting","service":"basalt"}` before the model is
  registered; then 200 `{"status":"ok","service":"basalt","model":..,"loaded":bool,"loading":bool,
  "percent":..,"max_context":..}`. With `--health-loading 503` it answers 503 while loading (do not use it).
- `POST /unload`: 200 `{"status":...}` or **409 when a request is running** - identical to Strata.
  `POST /load` also exists. `/status`, `/metrics` (JSON), `/slots` exist.
- Without `--web-port`, one port serves everything (API + controls + /health). Without `--lazy` the model loads
  at start; a failed start-up load ends the server.
- Its own engine log: `~/.cache/basalt/<id>/engine.log`; stdout carries the server log (the app already writes
  stdout to a timestamped `<log_prefix>-<stamp>.log`).

### Coexistence (corrected after testing)
`detector.TREE_PROTECTED` protects `python`, `strata`, ... by name for the "close apps to free memory" sweep.
`basalt` was not there, but a running Basalt server was already safe: its tree holds the `.venv` python child, and
Rule B drops any tree that contains a protected name. The gap was narrower: a lone `basalt.exe` (its python not yet
started, or already gone) could be offered. Adding `basalt` closes that; the test covers the lone case.

### Model pack
At recon time the `.basalt` file was still downloading. It finished later the same day (63,164,235,796 bytes);
its published sha256 is 3044bc42...e6de and must match before any live test.

### Machine
64 GB RAM, RTX 5070 Ti 16 GB (Blackwell: the fork's requirement).

## 2. Design

### Shape (the one workable option)
- New `engines/basalt.py`, `BasaltEngine`, `id = "basalt"`, `name = "Basalt"`, `default_port = 8090`,
  `log_prefix = "basalt"`.
- Config: the existing keys only. A future official Basalt install changes `launch_cmd[0]`, the pack path and
  `launch_cwd`; nothing else. Parked under `engine_profiles["basalt"]` when Strata is live.
  ```json
  "backend": "basalt",
  "launch_cmd": ["D:\\basalt-nano\\basalt-nemochonk-nano\\bin\\basalt.exe", "serve",
                 "D:\\basalt-nano\\models\\nano\\NemoChonk-Nano-95B-A7B-MXFP4-MTP-VISION-V2.basalt",
                 "--host", "127.0.0.1", "--port", "8090", "--max-context", "32768",
                 "--conversation-cache-mib", "768"],
  "launch_cwd": "D:\\basalt-nano\\basalt-nemochonk-nano",
  "endpoint_url": "http://127.0.0.1:8090/v1",
  "port": 8090,
  "model_name": "NemoChonk-Nano-95B-A7B"
  ```
- Identity (strict, stop path): `is_server_process` = image `basalt.exe` whose argv[1] is `serve`.
  `verified_by_process` = its exe is the configured `launch_cmd[0]` and its explicit `--port` is ours.
  `owns_child` = a python.exe under the install root whose run target is `-m serve.server`, or a `basalt*.exe`
  under the install root. `probe_proves_identity = False` (as llama.cpp): `service == "basalt"` says a Basalt
  answers, but kill-grade proof comes from process facts, since any Basalt (e.g. a later official one) answers the
  same.
- Readiness: `probe` = GET /health; 503 "starting" counts as not answered yet; ready = 200, `service=="basalt"`,
  `loaded is True`.
- Stop: `CAP_UNLOAD` with Strata's semantics (POST /unload, 409 busy -> the app asks before forcing), then the
  normal process end of the verified root; the job object takes the children down.
- `plan_launch`: launch_cmd[0] must be an existing `basalt.exe`, argv[1] `serve`, an explicit `--port` equal to
  `port`, the pack file must exist. Arguments stay a list (rule 6).
- `protects_process`: exe under the install root, or `basalt.exe` with `serve` in argv.
- Not in v1: load-progress bar (would parse Basalt's log; needs a real log first, AGENTS.md), live metrics,
  RAM-mode estimate, find-install. The UI hides what the engine does not list.

### Coexistence (required, not optional)
Add `basalt` to `detector.TREE_PROTECTED` so a Basalt server is never offered for closing, whichever engine is
selected. `detector.py` is a protected file: it needs the stronger reviewer.

### Open decisions (D1-D4)
- **D1 Target build.** (a) Python 1.x only, the live build (recommended: it is what the tray runs; the Rust port is
  a follow-up, and with `backend: "basalt"` the Rust app today falls back to Strata and refuses to launch
  basalt.exe, so nothing unsafe happens). (b) Python and Rust in this branch (about twice the work; the Rust
  engine is several protected files). (c) Rust only (nothing changes for the tray until 2.0 is installed).
- **D2 Launcher.** (a) launch_cmd written straight into the config profile; `run-nano.bat` written for manual runs
  only (recommended: the app never runs a .bat, and a Basalt .bat parser would be new code in a protected file).
  (b) The engine reads `run-nano.bat` (parsed, never run) like Strata's run-*.bat, with a new parser.
- **D3 Ready timeout** (load takes minutes; global `ready_timeout_s` is 180). (a) Add `ready_timeout_s` to
  `engine_profiles.PROFILE_KEYS`, so each engine keeps its own; Basalt gets 1200 (recommended; not a protected
  file; unknown to Rust but preserved). (b) An engine-declared floor applied in `server_manager.py` (protected).
  (c) Raise the global to 1200 (no code; Strata's failure detection becomes 20 min).
- **D4 Serve flags on 64 GB / 16 GB.** The pack is 58.8 GiB, experts ~48 GB streamed from mapped RAM.
  (a) `--max-context 32768 --conversation-cache-mib 768`, spec at its MTP default (4), **no vision**
  (recommended: leaves the most RAM; vision stages the encoder in RAM). (b) same plus `--vision dynamic`.
  (c) `--max-context 65536`, no vision.

## 3. Tests planned (no real engine)
`tests/test_engine_basalt.py`: probe against fake /health replies (503 starting, 200 loading, 200 loaded, a
Strata reply on the port, garbage); unload codes 200/409/other; `is_server_process` / `owns_child` /
`verified_by_process` with fake processes, including look-alikes (basalt.exe without `serve`, another
install's basalt.exe, `python -m serve.server` outside the root, Strata's python); `plan_launch` refusals; the
profile round trip with unknown keys kept; detector protects basalt.exe (break-one-line checks for each).
Plus the existing suites (`tools\run_tests.py --ci`, ruff, mypy) to show Strata is unchanged.

## 4. Decisions taken and what was built (Rust app only)

- **D1 Target: Rust only** (owner's choice). The Python 1.x app is unchanged; with `backend: "basalt"` it falls back
  to Strata and refuses basalt.exe, so nothing unsafe happens there. Nothing changes on the tray until 2.0 is built
  and installed.
- **D2 Launcher: command in config.** `launch_cmd` is in the config; `D:\basalt-nano\run-nano.bat` exists for runs by
  hand only (timestamped log under `D:\basalt-nano\logs`). The app never reads or runs it.
- **D3 Ready wait: per engine.** Rust-only `engine_profiles::switch_own` parks and restores `ready_timeout_s` next to
  the launch keys. `PROFILE_KEYS` itself is unchanged so the golden comparison with Python still holds. Setting up
  Basalt raises the wait to at least 1200 s.
- **D4 Serve flags: configurable.** Settings > Engine for Basalt shows Context (16K-128K, default 32K), Pictures
  (vision off / dynamic), Speculative decoding (pack default, off, up to 2/3/4) and an Extra arguments field. All of
  them live only in `launch_cmd`; no new config keys. Extra arguments are checked before saving: flags the controls
  own are refused with "Use <control> for <flag>", and `--config`, `--lazy`, `--web-port`, `--health-loading` are
  refused outright (each would break readiness, the port check or identity).
- **Picker:** Basalt lists the `.basalt` packs of its own models folder (`basalt_models_folder` in state.json).

Code (each with tests; break-one-line checks done on every safety check):
- `core/src/engines/basalt.rs` (new, protected), `engines/mod.rs` (protected): identity, `/health` probe, unload
  (200 ok / 409 busy), launch check, process protection and ownership.
- `core/src/detector.rs` (protected): `basalt` in `TREE_PROTECTED`.
- `core/src/basalt_launch.rs`: pure flag helpers behind the Settings controls and the picker.
- `core/src/engine_profiles.rs`: `switch_own`.
- `app`: picker, Settings > Engine, window pictures; `system/src/launchers.rs`: pack listing.

Config: `%APPDATA%\AgentStartRs\config.json` got a parked `engine_profiles["basalt"]` (backend stays `strata`,
port 8080; backup `config.json.bak-before-basalt`). The Python 1.x config is untouched. A future official Basalt
install changes only `launch_cmd[0]`, the pack path and `launch_cwd`.

## 5. Live test (2026-12-18, owner's OK; Strata not running; Basalt started by hand, never through the app)

- **The configured flags do not load on this PC.** `serve PACK ... --max-context 32768 --conversation-cache-mib 768`
  (spec at the pack's MTP default) ended with "insufficient RAM for mapped experts (45466 MiB)" while 47.9 GB was
  free. The owner's own working run adds `--spec 0 --vram-reserve-mib 512`; without the MTP drafts the mapped
  experts need ~43.5 GB. An earlier owner run failed on VRAM ("insufficient free VRAM for BF16 trunk, cache and
  reserve").
- **A failed load:** /health 503 starting -> 200 `loading:true` -> 200 `loaded:false, loading:false` -> the server
  stops by itself and `basalt.exe` exits with **code 0**. The probe keeps waiting until the exit, then the start
  fails; code 0 is never restarted automatically. (`run-nano.bat`'s `if errorlevel 1 pause` does not fire.)
- **A good load (warm file cache): 21 s.** 503 starting (1 s) -> 200 `loading:true`, `percent` 1.. -> 200
  `loaded:true, max_context:32768`. Free RAM fell from 47.9 to 5.1 GB.
- **Process tree:** `basalt.exe serve` (root, 221 MB) -> conhost, `.venv\Scripts\python.exe` (6 MB, a uv trampoline)
  -> `%APPDATA%\uv\python\cpython-3.14...\python.exe` (92 MB, **outside the install root; it owns port 8090**) ->
  `bin\basalt.exe --serve --model ...` (43.6 GB, argv[1] is `--serve`, so it is never taken for a root).
  The app's stop ends the root, the trampoline and the inner `basalt.exe`, and leaves the uv python to the job.
- **Unload:** during a running request 409 `{"status": "busy"}`; idle 200 `{"status": "unloaded"}` in ~5 s; the
  inner `basalt.exe` exits and free RAM returns to 47.9 GB; /health then says `loaded:false, loading:false`.
- **Stop:** ending only the root by pid ended every process of the tree within 5 s, the uv python included (the
  kill-on-close job works); port 8090 stopped answering.
- Still unverified: a cold-cache load time (the file was in the OS cache), and how the memory watch behaves with
  ~5 GB free while Basalt serves (its floor is about 6% of RAM).
