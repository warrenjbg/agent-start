"""Thread-safe, atomic access to config.json for Agent Start."""
from __future__ import annotations

import copy
import json
import os
import re
import shutil
import stat
import sys
import tempfile
import threading
import time
from collections.abc import Callable
from pathlib import Path

FROZEN = bool(getattr(sys, "frozen", False))
# Code/bundle dir. Frozen (PyInstaller one-folder): read-only files live in sys._MEIPASS (…\_internal).
APP_DIR = Path(getattr(sys, "_MEIPASS", Path(__file__).resolve().parent))
# Writable data dir. Installed under Program Files the bundle is read-only, so config + logs live in
# %APPDATA%\AgentStart. From source they stay next to the code. AGENT_START_HOME overrides both.
if os.environ.get("AGENT_START_HOME"):
    DATA_DIR = Path(os.environ["AGENT_START_HOME"])
elif FROZEN:
    DATA_DIR = Path(os.environ.get("APPDATA") or Path.home() / "AppData" / "Roaming") / "AgentStart"
else:
    DATA_DIR = APP_DIR
CONFIG_PATH = DATA_DIR / "config.json"
LOG_DIR = DATA_DIR / "logs"
STATE_PATH = DATA_DIR / "state.json"          # small runtime memory (e.g. last cold-load duration)
BUNDLED_CONFIG = APP_DIR / "config.default.json"


# Before v1.5 the app was called "Hermes Controller" and kept its data here; moved over once on first launch.
LEGACY_DATA_DIR = (Path(os.environ.get("APPDATA") or Path.home() / "AppData" / "Roaming") / "HermesController"
                   if FROZEN and not os.environ.get("AGENT_START_HOME") else None)


def migrate_legacy_data(legacy: Path | None = None, target: Path | None = None) -> bool:
    """Copy the old data folder (settings, pins, apps waiting to be reopened, logs) into a NEW data dir.
    Never overwrites: only runs when the target has no config.json yet. Best effort; returns True if copied."""
    legacy = LEGACY_DATA_DIR if legacy is None else legacy
    target = DATA_DIR if target is None else target
    try:
        if legacy is None or not (legacy / "config.json").is_file() or (target / "config.json").exists():
            return False
        shutil.copytree(legacy, target, dirs_exist_ok=True)
        return True
    except Exception:  # noqa: BLE001
        return False


def ensure_data_dir() -> None:
    """Create DATA_DIR (moving the pre-v1.5 data over once) and, on first run of an installed build, seed
    config.json from the bundled default. Temp files save_config left behind (a crash between writing and the
    rename) are removed once they are an hour old."""
    migrate_legacy_data()
    DATA_DIR.mkdir(parents=True, exist_ok=True)
    LOG_DIR.mkdir(parents=True, exist_ok=True)
    if not CONFIG_PATH.exists() and BUNDLED_CONFIG.exists():
        shutil.copyfile(BUNDLED_CONFIG, CONFIG_PATH)
    clean_temp_files()


TEMP_MAX_AGE_S = 3600.0
# exactly the names save_config's tempfile.mkstemp(prefix=".config-", suffix=".json") makes
CONFIG_TEMP_RE = re.compile(r"\.config-[a-z0-9_]{8}\.json")


def remove_stale_temps(folder: Path | str, name_re: re.Pattern[str], *, max_age_s: float = TEMP_MAX_AGE_S,
                       now: float | None = None) -> int:
    """Remove the files directly in folder whose whole name matches name_re (a temp name this app makes) and that
    were last written more than max_age_s ago. Plain files only: never a link, a folder or a reparse point; no
    subfolder is read. Best effort, never raises; returns how many were removed."""
    removed = 0
    t = time.time() if now is None else now
    try:
        names = os.listdir(folder)
    except OSError:
        return 0
    for nm in names:
        if not name_re.fullmatch(nm):
            continue
        p = os.path.join(folder, nm)
        try:
            st = os.lstat(p)
            if not stat.S_ISREG(st.st_mode) or getattr(st, "st_file_attributes", 0) & 0x400:
                continue
            if t - st.st_mtime < max_age_s:
                continue                 # may belong to a save that is running right now
            os.remove(p)
            removed += 1
        except OSError:
            continue
    return removed


def clean_temp_files(folder: Path | str | None = None, *, max_age_s: float = TEMP_MAX_AGE_S,
                     now: float | None = None) -> int:
    """Start-up: remove save_config's own leftover temp files (.config-XXXXXXXX.json) from the data folder."""
    return remove_stale_temps(DATA_DIR if folder is None else folder, CONFIG_TEMP_RE, max_age_s=max_age_s, now=now)


def load_state() -> dict:
    try:
        with open(STATE_PATH, "r", encoding="utf-8-sig") as f:
            data = json.load(f)
        return data if isinstance(data, dict) else {}
    except (OSError, ValueError):
        return {}


def save_state(update: dict) -> None:
    """Merge `update` into state.json (best effort; never raises). The read-modify-write is one locked step,
    so two threads saving different keys cannot drop each other's update."""
    try:
        with _lock:
            state = load_state()
            state.update(update)
            save_config(state, STATE_PATH)
    except Exception:  # noqa: BLE001
        pass


DEFAULTS: dict = {
    "target_os": "windows",
    "backend": "strata",
    "model_name": "swift-1.5-iq3_s",
    "strata_dir": "",
    "launcher_bat": "",          # full path of the chosen run-*.bat (v1.0: a name relative to strata_dir)
    "launch_cmd": [],            # argv parsed from that .bat (launcher_bat.py); the .bat itself is never run
    "launch_cwd": "",            # directory the .bat starts the server from ("" = strata_dir)
    "endpoint_url": "http://127.0.0.1:8080/v1",
    "port": 8080,
    "ready_timeout_s": 180,
    "stop_timeout_s": 20,
    "min_ram_mb": 250,
    "min_vram_mb": 200,
    "min_game_ram_mb": 50,
    "game_exclude": ["wallpaper32.exe", "wallpaper64.exe"],
    "game_dirs": ["steamapps", "Epic Games", "Riot Games", "XboxGames", "GOG Galaxy", "Battle.net"],
    "user_whitelist": [],
}

_lock = threading.RLock()


def load_config(path: Path | str | None = None) -> dict:
    """Return config.json merged over DEFAULTS (a fresh deep copy; callers may mutate it)."""
    p = Path(path) if path else CONFIG_PATH
    with _lock:
        cfg = copy.deepcopy(DEFAULTS)
        try:
            with open(p, "r", encoding="utf-8-sig") as f:
                data = json.load(f)
        except FileNotFoundError:
            return cfg
        if not isinstance(data, dict):
            raise ValueError(f"{p} must contain a JSON object")
        cfg.update(data)
        return cfg


def _replace(src: str, dst: Path) -> None:
    """os.replace with a few retries: on Windows a scanner/indexer holding `dst` open makes it fail briefly."""
    for attempt in range(5):
        try:
            os.replace(src, dst)
            return
        except PermissionError:
            if attempt == 4:
                raise
            time.sleep(0.05 * (attempt + 1))


def save_config(cfg: dict, path: Path | str | None = None) -> None:
    """Atomically write cfg to config.json (temp file in the same dir + os.replace)."""
    p = Path(path) if path else CONFIG_PATH
    with _lock:
        p.parent.mkdir(parents=True, exist_ok=True)
        fd, tmp = tempfile.mkstemp(prefix=".config-", suffix=".json", dir=str(p.parent))
        try:
            with os.fdopen(fd, "w", encoding="utf-8") as f:
                json.dump(cfg, f, indent=2, ensure_ascii=False)
                f.write("\n")
                f.flush()
                os.fsync(f.fileno())
            _replace(tmp, p)
        except BaseException:
            try:
                os.unlink(tmp)
            except OSError:
                pass
            raise


def update(fn: Callable[[dict], None], *, path: Path | str | None = None) -> dict:
    """One locked read-modify-write of config.json: load it (merged over DEFAULTS), let fn(cfg) change that dict in
    place, save it, and return the saved dict. Two threads that each change a different key cannot drop each
    other's change. An exception from fn (or from loading) propagates and nothing is written."""
    with _lock:
        cfg = load_config(path)
        fn(cfg)
        save_config(cfg, path)
        return cfg


def server_root(endpoint_url: str) -> str:
    """'http://127.0.0.1:8080/v1' -> 'http://127.0.0.1:8080'."""
    url = endpoint_url.rstrip("/")
    return url[: -len("/v1")] if url.endswith("/v1") else url
