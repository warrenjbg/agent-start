"""toasts.py: titles/messages are data, never code. Runs PowerShell only to PARSE the XML back (no toast shown)."""
from __future__ import annotations

import os
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT))

import toasts  # noqa: E402

PASSES, FAILS = 0, []


def check(cond, msg: str) -> None:
    global PASSES
    if cond:
        PASSES += 1
    else:
        FAILS.append(msg)
        print(f"FAIL: {msg}")


def main() -> int:
    ps = toasts._powershell()
    check(os.path.isabs(ps) and os.path.isfile(ps) and os.path.basename(ps).lower() == "powershell.exe"
          and "system32" in ps.lower(), f"PowerShell is started by its full System32 path ({ps})")
    hostile = [
        "$(7*6) PROBE $env:USERNAME",
        "Cash$Grab `whoami` \"@ quotes \"",
        "<b>bold</b> & ]]> <![CDATA[ x ]]>",
        "'; Remove-Item C:\\nope; '",
        "@\"\n$(1+1)\n\"@",
        "ELDEN RING™ — ünïcødé 日本語",
    ]
    for t in hostile:
        msg = f"{t} started while Strata is running (~49 GB)."
        out = toasts.echo(t, msg, [("Turn off Strata", "agentstart://game-off")])
        want_t = toasts._clean(t, 120)
        check(len(out) >= 3 and out[0] == want_t, f"title read back verbatim: {t!r} -> {out[:1]!r}")
        check(len(out) >= 3 and out[1] == toasts._clean(msg), f"message read back verbatim ({t!r})")
        check(len(out) >= 3 and out[2] == "Turn off Strata|agentstart://game-off", f"button intact ({out[2:3]!r})")
        check("42" not in out[0] or "42" in t, f"nothing evaluated ({out[0]!r})")
        check(os.environ.get("USERNAME", "zzz") not in out[0] or os.environ.get("USERNAME", "") in t,
              "no $env expansion")
    x = toasts.build_xml("a & b", "c < d", buttons=[("x\"y", "agentstart://game-off")], launch="agentstart://show")
    check("a &amp; b" in x and "c &lt; d" in x and ("content='x\"y'" in x or 'content="x&quot;y"' in x), f"XML escaping ({x[:200]})")
    check('launch="agentstart://show"' in x and 'activationType="protocol"' in x, "launch attribute")
    check(toasts._clean("a\x00b\x1bc") == "a b c", "control characters removed")
    check(len(toasts._clean("x" * 1000)) == toasts.MAX_TEXT, "length bounded")
    check("$env:" + toasts.ENV_XML in toasts.SCRIPT and "{" not in toasts.SCRIPT.replace("{ ", ""),
          "the shown script is a constant that reads the XML from the environment")

    # attributes (launch, button URLs, icon path) are cleaned too: no control characters, a too-long one left out
    x = toasts.build_xml("t", "m", buttons=[("Go", "agentstart://game-off\x00\x1b\n&x=1")],
                         launch="agentstart://show\r\n\x07")
    check("\x00" not in x and "\x1b" not in x and "\x07" not in x and "\n" not in x and "\r" not in x
          and "&#10;" not in x and "&#13;" not in x, f"control characters removed from attributes ({x!r})")
    check('launch="agentstart://show"' in x and "agentstart://game-off" in x and "&amp;x=1" in x,
          f"attribute values kept apart from the control characters ({x})")
    x = toasts.build_xml("t", "m", buttons=[("Long", "agentstart://" + "a" * 2000), ("Ok", "agentstart://ok")],
                         launch="agentstart://" + "b" * 2000)
    check("a" * 100 not in x and "b" * 100 not in x and "launch=" not in x and 'arguments="agentstart://ok"' in x
          and x.count("<action ") == 1, "an over-long URL is left out (not cut to another URL); the others stay")
    x = toasts.build_xml("t", "m", buttons=[("Empty", "\x00\x01")])
    check("<action" not in x and "<actions>" not in x, "a button whose URL is only control characters is left out")
    with tempfile.TemporaryDirectory() as td:
        icon = os.path.join(td, "icon.png")
        Path(icon).write_bytes(b"\x89PNG")
        x = toasts.build_xml("t", "m", icon=icon + "\x00")
        check(f'src="{icon}"' in x or f"src='{icon}'" in x, f"icon path cleaned, then still found ({x[:160]})")
        check("<image" not in toasts.build_xml("t", "m", icon=icon + "x" * 2000), "an over-long icon path is left out")

        # no System32 PowerShell: fail closed - nothing started, never a bare "powershell.exe"
        saved = {k: os.environ.get(k) for k in ("SystemRoot", "windir")}
        started: list = []
        real_popen = subprocess.Popen

        def recorder(*a, **k):
            started.append(a[0] if a else k.get("args"))
            raise AssertionError("must not start anything")
        subprocess.Popen = recorder  # type: ignore[assignment, misc]
        try:
            os.environ["SystemRoot"] = td
            os.environ["windir"] = td
            check(toasts._powershell() is None, "PowerShell missing from System32 -> None (no bare-name fallback)")
            check(toasts.show("t", "m", "app") is False and not started,
                  f"show() without PowerShell: False, nothing started ({started!r})")
            try:
                toasts.echo("t", "m")
                check(False, "echo() without PowerShell raises")
            except FileNotFoundError:
                check(not started, "echo() without PowerShell raises FileNotFoundError, nothing started")
        finally:
            subprocess.Popen = real_popen  # type: ignore[misc]
            for k, v in saved.items():
                if v is None:
                    os.environ.pop(k, None)
                else:
                    os.environ[k] = v
    check(toasts._powershell() == ps, "the real System32 path again once SystemRoot is restored")
    print(f"RESULT: {PASSES} passed, {len(FAILS)} failed")
    return 1 if FAILS else 0


if __name__ == "__main__":
    sys.exit(main())
