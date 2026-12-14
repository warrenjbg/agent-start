"""config_store: the one-time move of the pre-v1.5 data folder ("Hermes Controller") to the new name."""
from __future__ import annotations

import json
import os
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
os.environ["AGENT_START_HOME"] = tempfile.mkdtemp(prefix="as_cfg_")   # never the real %APPDATA%

import config_store as cs  # noqa: E402

PASSES, FAILS = 0, []


def check(cond: bool, msg: str) -> None:
    global PASSES
    if cond:
        PASSES += 1
        print(f"[PASS] {msg}")
    else:
        FAILS.append(msg)
        print(f"[FAIL] {msg}")


def main() -> int:
    check(cs.LEGACY_DATA_DIR is None, "no legacy migration when AGENT_START_HOME is set (tests, from source)")
    tmp = Path(tempfile.mkdtemp(prefix="as_mig_"))
    old, new = tmp / "HermesController", tmp / "AgentStart"
    (old / "logs").mkdir(parents=True)
    (old / "config.json").write_text(json.dumps({"strata_dir": "X"}), encoding="utf-8")
    (old / "state.json").write_text(json.dumps({"pinned": ["vram"], "reopen_pending": {"records": [1]}}),
                                    encoding="utf-8")
    (old / "logs" / "controller.log").write_text("old log\n", encoding="utf-8")

    check(cs.migrate_legacy_data(old, new) is True, "old data copied to the new folder")
    check(json.loads((new / "config.json").read_text(encoding="utf-8")) == {"strata_dir": "X"}, "settings kept")
    st = json.loads((new / "state.json").read_text(encoding="utf-8"))
    check(st.get("pinned") == ["vram"] and st.get("reopen_pending"), "pins + pending reopen kept")
    check((new / "logs" / "controller.log").is_file(), "logs kept")
    check((old / "config.json").is_file(), "old folder left in place (nothing deleted)")

    (new / "config.json").write_text(json.dumps({"strata_dir": "NEW"}), encoding="utf-8")
    check(cs.migrate_legacy_data(old, new) is False
          and json.loads((new / "config.json").read_text(encoding="utf-8")) == {"strata_dir": "NEW"},
          "never overwrites an existing new config")
    check(cs.migrate_legacy_data(tmp / "missing", tmp / "other") is False and not (tmp / "other").exists(),
          "no old folder -> nothing happens")
    check(cs.migrate_legacy_data(None, tmp / "x") is False, "no legacy dir -> nothing happens")

    # update(): one locked read-modify-write; two threads changing different keys keep both changes
    import threading
    cfg_path = tmp / "upd" / "config.json"
    cs.save_config({"a": 0, "b": 0}, cfg_path)
    out = cs.update(lambda c: c.__setitem__("x", 1), path=cfg_path)
    disk = json.loads(cfg_path.read_text(encoding="utf-8"))
    check(out["x"] == 1 and disk["x"] == 1 and disk["a"] == 0 and out == disk,
          "update: fn changes the loaded dict, it is saved and returned")
    check(cs.update.__code__.co_varnames[0] == "fn", "update(fn, ...) keeps the agreed signature")

    def bump(key: str) -> None:
        for _ in range(50):
            cs.update(lambda c: c.__setitem__(key, c[key] + 1), path=cfg_path)
    ts = [threading.Thread(target=bump, args=(k,)) for k in ("a", "b")]
    for t in ts:
        t.start()
    for t in ts:
        t.join(30)
    disk = json.loads(cfg_path.read_text(encoding="utf-8"))
    check(disk["a"] == 50 and disk["b"] == 50, f"update: no lost update between two threads ({disk['a']}, {disk['b']})")

    def boom(c: dict) -> None:
        c["x"] = 99
        raise RuntimeError("no")
    try:
        cs.update(boom, path=cfg_path)
        raised = False
    except RuntimeError:
        raised = True
    check(raised and json.loads(cfg_path.read_text(encoding="utf-8"))["x"] == 1,
          "update: an exception in fn propagates and nothing is written")

    # leftover temp files of save_config: only its own naming, only older than an hour, only plain files
    import time
    tdir = tmp / "temps"
    tdir.mkdir()
    old_t = time.time() - 2 * 3600
    stale = tdir / ".config-ab12cd_9.json"
    young = tdir / ".config-zz99yy88.json"
    others = [tdir / ".config-short.json", tdir / "config.json", tdir / ".config-ab12cd_9.json.bak",
              tdir / ".usage-ab12cd_9.tmp", tdir / "config-ab12cd_9.json"]
    for p in (stale, young, *others):
        p.write_text("{}", encoding="utf-8")
    for p in (stale, *others):
        os.utime(p, (old_t, old_t))
    (tdir / ".config-dir12345.json").mkdir()
    n = cs.clean_temp_files(tdir)
    check(n == 1 and not stale.exists(), f"temp clean-up removes the stale .config-XXXXXXXX.json ({n})")
    check(young.exists() and all(p.exists() for p in others) and (tdir / ".config-dir12345.json").is_dir(),
          "temp clean-up leaves a fresh temp, other names and a folder alone")
    cs.save_config({"k": 1}, tdir / "x.json")
    check(not [p for p in tdir.iterdir() if p.name.startswith(".config-") and p.is_file()
               and p.name not in (young.name, ".config-short.json", ".config-ab12cd_9.json.bak")],
          "save_config leaves no temp file behind")
    left = Path(cs.DATA_DIR) / ".config-q1w2e3r4.json"
    Path(cs.DATA_DIR).mkdir(parents=True, exist_ok=True)
    left.write_text("{}", encoding="utf-8")
    os.utime(left, (old_t, old_t))
    cs.ensure_data_dir()
    check(not left.exists(), "ensure_data_dir (start-up) cleans the data folder's stale config temps")

    d = json.loads((ROOT / "config.default.json").read_text(encoding="utf-8"))
    check(d.get("strata_dir") == "" and d.get("launch_cmd") == [] and d.get("launcher_bat") == "",
          "shipped default config has no machine paths")
    check(d.get("endpoint_url") == "http://127.0.0.1:8080/v1" and isinstance(d.get("user_whitelist"), list),
          "shipped default config is complete")
    print(f"\nRESULT: {PASSES} passed, {len(FAILS)} failed")
    return 1 if FAILS else 0


if __name__ == "__main__":
    sys.exit(main())
