"""Build guard for the Rust build (build_rust.bat): the release keys compiled into the Rust app are the ones in
update_sig.PUBLIC_KEYS, which tools/check_release_keys.py has just checked.

The Rust test update_sig::golden_shipped_keys compares the Rust PUBLIC_KEYS with the golden file
agent-start/crates/core/tests/golden/update_sig.json (made from update_sig.py by agent-start/xtask/golden.py). This
checks that golden file against update_sig.py itself, so a key change in update_sig.py cannot pass with a stale
golden file. Reads public keys only; writes nothing.

Exit 0: the golden file lists exactly update_sig.PUBLIC_KEYS. Exit 1: it does not, or cannot be read.
"""
from __future__ import annotations

import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))
GOLDEN = ROOT / "agent-start" / "crates" / "core" / "tests" / "golden" / "update_sig.json"


def main() -> int:
    import update_sig
    want = [k.hex() for k in update_sig.PUBLIC_KEYS]
    try:
        have = json.loads(GOLDEN.read_text(encoding="utf-8"))["shipped_keys"]
    except (OSError, ValueError, KeyError, TypeError) as e:
        print(f"ERROR: cannot read the shipped keys from {GOLDEN}: {e}")
        return 1
    if have != want:
        print(f"ERROR: {GOLDEN.name} does not list update_sig.PUBLIC_KEYS; run")
        print(r"       .venv\Scripts\python.exe agent-start\xtask\golden.py update_sig")
        print("       and copy the keys into agent-start/crates/core/src/update_sig.rs PUBLIC_KEYS.")
        return 1
    print(f"Rust release keys: golden file matches update_sig.PUBLIC_KEYS ({len(want)} keys)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
