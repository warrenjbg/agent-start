"""Golden data for the Rust port of launcher_bat (the parser): recorded .bat TEXTS run through the real Python
functions inside a fake PC (files, drive types, environment, shutil.which, os.stat, config file bytes).

The fake PC ("worlds") is written into the JSON, and the Rust test builds the same fake from it, so both sides see
the same world. Nothing is written or run: the .bat texts are strings, every file-system call is answered by the
fake (launcher_bat's `os`, `shutil`, `open` and `drive_is_fixed` are patched while the functions run).
"""
from __future__ import annotations

import io
import json
import locale
import ntpath
import stat as _stat
import types
from unittest import mock

NAME = "launcher_bat"

S = r"C:\Strata"
PY = S + r"\.venv\Scripts\python.exe"
SRV = S + r"\serve\server.py"
EVIL = "evilhost"

WORLDS = {
    "main": {
        "cwd": r"C:\Work",
        "files": [PY, SRV, S + r"\py.exe", S + r"\strata-a.json", S + r"\strata-b.json", S + r"\strata-c.json",
                  S + r"\strata-bom.json", S + r"\strata-blank.json", S + r"\strata-list.json", S + r"\strata-bad.json",
                  S + r"\strata-cloud.json", S + r"\strata-big.json", S + r"\cfg.txt", S + r"\strata-x.json",
                  r"C:\Python312\python.exe", r"C:\Shims\python3.bat", r"C:\Shims\pyshim.cmd",
                  r"D:\Engines\Strata-9\.venv\Scripts\python.exe", r"D:\Engines\Strata-9\serve\server.py",
                  r"D:\Engines\Strata-9\cfg\m.json", r"Z:\tools\python.exe", r"E:\Strata\serve\server.py",
                  r"C:\Work\python.exe", r"C:\v\Scripts\python.cmd", r"C:\Strata\tools\pythonw.com",
                  r"C:\Users\me\Desktop\python.exe"],
        "fixed": ["C", "D"],
        "env": {"PATH": r'C:\Nope; \\evilhost\share\bin ;"C:\Python312";Z:\tools;;relbin;C:\Shims',
                "PATHEXT": ".COM;.EXE;.BAT;.CMD", "STRATA": S, "PORTX": "8777", "USERPROFILE": r"C:\Users\me",
                "MIXED": "%PORTX%"},
        "which": {"python3": r"C:\Shims\python3.bat", "pyshim": r"C:\Shims\pyshim.cmd", "python9": r"C:\x\python9.EXE"},
        "stat": {S + r"\strata-big.json": [True, 2_000_000, 0], S + r"\strata-cloud.json": [True, 10, 0x400000],
                 S + r"\dir.json": [False, 0, 16]},
        "content": {
            S + r"\strata-a.json": '{"model_name": "model-a"}',
            S + r"\strata-b.json": '{"model": "  model-b  ", "model_name": "ignored"}',
            S + r"\strata-c.json": "{not json",
            S + r"\strata-bom.json": '\ufeff{"model": "bom-model"}',
            S + r"\strata-blank.json": '{"model": "   ", "model_name": 5}',
            S + r"\strata-list.json": '["model", "x"]',
            S + r"\strata-bad.json": [0x7B, 0x22, 0x6D, 0x6F, 0x64, 0x65, 0x6C, 0x22, 0x3A, 0x22, 0xFF, 0x22, 0x7D],
            S + r"\strata-cloud.json": '{"model": "cloud"}',
            S + r"\strata-x.json": '{"model_name": "x\\u00e9 model", "model": ""}',
            S + r"\cfg.txt": '{"model": "from-txt"}',
            r"D:\Engines\Strata-9\cfg\m.json": '{"model": "m9"}',
        },
    },
    "shims": {
        "cwd": r"C:\Work",
        "files": [r"C:\Shims\python.bat", SRV, r"C:\v\Scripts\python.cmd"],
        "fixed": ["C"],
        "env": {"PATH": r"C:\Shims"},
        "which": {"python": r"C:\Shims\python.bat"},
        "stat": {},
        "content": {},
    },
    "empty": {"cwd": r"D:\x", "files": [], "fixed": ["C", "D", "E"], "env": {}, "which": {}, "stat": {},
              "content": {}},
}


def key(p: str) -> str:
    return ntpath.normcase(ntpath.normpath(p))


class World:
    def __init__(self, d: dict) -> None:
        self.d = d
        self.files = {key(f) for f in d["files"]}
        self.stats = {key(k): v for k, v in d["stat"].items()}
        self.content = {key(k): (v.encode("utf-8") if isinstance(v, str) else bytes(v))
                        for k, v in d["content"].items()}

    def abspath(self, p):
        return ntpath.normpath(p if ntpath.isabs(p) else self.d["cwd"] + "\\" + p)

    def isfile(self, p):
        return key(p) in self.files

    def fixed(self, letter):
        return letter.upper() in self.d["fixed"]

    def which(self, name):
        return self.d["which"].get(name.lower())

    def stat(self, p):
        k = key(p)
        if k in self.stats:
            reg, size, attrs = self.stats[k]
        elif k in self.files:
            reg, size, attrs = True, len(self.content.get(k, b"")), 0
        else:
            raise FileNotFoundError(p)
        return types.SimpleNamespace(st_mode=(_stat.S_IFREG if reg else _stat.S_IFDIR) | 0o644, st_size=size,
                                     st_file_attributes=attrs)

    def open(self, p, mode="r", encoding=None, **_kw):
        k = key(p)
        if k not in self.files:
            raise FileNotFoundError(p)
        raw = io.BytesIO(self.content.get(k, b""))
        return raw if "b" in mode else io.TextIOWrapper(raw, encoding=encoding)

    def patches(self, lb):
        path = types.SimpleNamespace(**{n: getattr(ntpath, n) for n in (
            "normpath", "isabs", "join", "split", "splitext", "splitdrive", "basename", "dirname", "normcase")})
        path.isfile, path.abspath = self.isfile, self.abspath
        fake_os = types.SimpleNamespace(path=path, sep="\\", pathsep=";", environ=dict(self.d["env"]),
                                        stat=self.stat)
        return [mock.patch.object(lb, "os", fake_os), mock.patch.object(lb, "shutil", types.SimpleNamespace(
                    which=self.which)), mock.patch.object(lb, "drive_is_fixed", self.fixed),
                mock.patch.object(lb, "open", self.open, create=True)]


class inside:
    """with inside(world, lb): launcher_bat sees only the fake PC."""

    def __init__(self, world: World, lb) -> None:
        self.ps = world.patches(lb)

    def __enter__(self):
        for p in self.ps:
            p.start()

    def __exit__(self, *exc):
        for p in reversed(self.ps):
            p.stop()


GOOD = f'"{PY}" "{SRV}" --port 8300\n'

TEXTS = [
    # --- tests/test_launcher_bat.py shapes
    f'@echo off\r\r\ntitle x\r\r\ncd /d "{S}"\r\r\n"{PY}" "{SRV}" "--engine" "strata" "--config" '
    f'"{S}\\strata-x.json" "--port" "8123" "--open"\r\r\nif errorlevel 1 pause\r\r\n',
    '@echo off\ncd /d "%~dp0"\n".venv\\Scripts\\python.exe" serve\\server.py ^\n    --engine strata ^\n'
    '    --config strata-a.json ^\n    --open --port=9001\n',
    '@echo off\nsetlocal\nrem a comment mentioning python serve\\server.py --port 1\n:: another comment\n'
    'set ROOT=%~dp0\nset "PY=%ROOT%.venv\\Scripts\\python.exe"\nset PORT=8765\npushd "%ROOT%"\n'
    'call "%PY%" -u "%ROOT%serve\\server.py" --engine strata --config "%ROOT%strata-b.json" '
    '--port %PORT% --open > "%ROOT%out.log" 2>&1\n',
    '@echo off\ncd /d "D:\\Engines\\Strata-9"\nstart "" /b .venv\\Scripts\\python.exe serve\\server.py '
    '--config cfg\\m.json\n',
    f'@cd /d "{S}" && "{PY}" "{SRV}" --port 8500 --open || pause\n',
    f'if exist "{PY}" ("{PY}" "{SRV}" --open --port 8600)\n',
    f'(\n  "{PY}" "{SRV}" --port 8601\n)\n',
    'cd /d "C:\\Program Files\\My Strata"\n"C:\\Program Files\\My Strata\\.venv\\Scripts\\python.exe" '
    '"C:\\Program Files\\My Strata\\serve\\server.py" --config "C:\\Program Files\\My Strata\\strata a.json"\n',
    "python.exe C:/Strata/serve/server.py --port 8080\n",
    "@echo off\necho hello\npause\n",
    f'"{PY}" "{S}\\bench\\server.py" --port 8080\n',
    f'"{PY}" "{S}\\notserve\\server.py"\n',
    f'rem "{PY}" "{SRV}"\n',
    f'notepad.exe "{SRV}"\n',
    f'echo "{PY}" > "{SRV}"\n',
    f'"{PY}" "{SRV}" --port abc\n',
    f'"{PY}" "{SRV}" --port 70000\n',
    '"%~dp0python.bat" serve\\server.py --port 8080\n',
    '"%~dp0python.cmd" serve\\server.py\n',
    "C:\\evil\\python_payload.exe serve\\server.py\n",
    "pyenv-shim.bat serve\\server.py\n",
    "python serve\\server.py\n",
    "python3 serve\\server.py\n",
    "pyshim serve\\server.py\n",
    "python9 serve\\server.py\n",
    "pythonw serve\\server.py\n",
    "..\\v\\Scripts\\python serve\\server.py\n",
    "..\\v\\Scripts\\python3 serve\\server.py\n",
    "tools\\pythonw serve\\server.py\n",
    f'"{S}\\py.exe" -3.12 -u "{SRV}" --port 8200\n',
    f'"{S}\\py.exe" -V:3.12 "{SRV}"\n',
    f'"{S}\\py.exe" -3-64 "{SRV}"\n',
    f'"{S}\\py.exe" -u -3 "{SRV}"\n',
    f'"{PY}" -3 "{SRV}"\n',
    f'"{PY}" -c "import os;os.system(\'calc\')" "{SRV}"\n',
    f'"{PY}" -m evilmod "{SRV}"\n',
    f'"{PY}" -u -c x "{SRV}"\n',
    f'"{PY}" -uc x "{SRV}"\n',
    f'"{PY}" -mevil "{SRV}"\n',
    f'"{PY}" C:\\evil\\stage.py "{SRV}"\n',
    f'"{PY}" -- "{SRV}"\n',
    f'"{PY}" -W error::evil.Warn "{SRV}"\n',
    f'"{PY}" -Werror::a.b "{SRV}"\n',
    f'"{PY}" -W ignore::DeprecationWarning:mod.x "{SRV}"\n',
    f'"{PY}" -X "{SRV}"\n',
    f'"{PY}" -X\n',
    f'"{PY}" -u -B -OO -E -s -S -q -I -uB -X utf8 -Xfrozen_modules=off -W ignore -Wignore::DeprecationWarning '
    f'"{SRV}" --port 8201\n',
    f'"{PY}" "{SRV}" -c x -m y C:\\other.py\n',
    f'echo usage: python -c "print(1)" serve\\server.py --port 9999\n{GOOD}',
    f'echo python serve\\server.py --port 9999 & {GOOD}',
    f'title python serve\\server.py --port 9998\n@echo.python serve\\server.py\n{GOOD}',
    f'cd . & rem python -c x serve\\server.py & python serve\\server.py\n{GOOD}',
    f'goto :run\npython -c "x" serve\\server.py\n:run\n{GOOD}',
    f'call :prep\n{GOOD}:prep\nexit /b\n',
    f'if errorlevel 1 goto fail\n{GOOD}',
    f'{GOOD}goto :eof\n"{PY}" "{SRV}" --port 8301\n',
    f'{GOOD}exit /b %ERRORLEVEL%\n"{PY}" -c x "{SRV}"\n',
    f'exit /b 0\n{GOOD}',
    f'if exist C:\\nonexistent python -c "x" serve\\server.py\n{GOOD}',
    f'for %%a in (1) do "{PY}" "{SRV}"\n',
    f'if exist x (\n  echo starting\n  "{PY}" "{SRV}"\n)\n',
    f'if exist x (echo a) else (\n"{PY}" "{SRV}"\n)\n',
    f'cd /d x || "{PY}" "{SRV}"\n',
    f'if not exist "{SRV}" (\n  echo serve\\server.py is missing (reinstall)\n  pause\n  exit /b 1\n)\n'
    f'if errorlevel 1 exit /b\n{GOOD}if errorlevel 1 pause\n',
    GOOD + GOOD,
    f'"{PY}" "{SRV}" & python serve\\server.py\n',
    f'start "" "{PY}" "{SRV}"\n{GOOD}',
    "set P=8400\npython serve\\server.py %~1 --port %P%\n",
    "python serve\\server.py %1 %~dp2 --port 8401\n",
    "python serve\\server.py >log.txt --port 9000\n",
    'python serve\\server.py 2>>"err log.txt" --engine strata 1>&2 --port 9001 <nul\n',
    "set X=1 & python serve\\server.py --port 8090\n",
    "set P=8091 & echo hi\npython serve\\server.py --port %P%\n",
    'start "" /D C:\\Other python serve\\server.py\n',
    'start "Strata" /D "C:\\Pro Files\\S" /min "python.exe" serve\\server.py --port 8092\n',
    "start /DC:\\S2 /b python serve\\server.py\n",
    'start /node 1 /affinity 3 /high "" python serve\\server.py\n',
    'start "a" "b" python serve\\server.py\n',
    "start\n",
    f'set P={PY}\n"%P:~0,40%" "{SRV}"\n',
    f'set R=X:\\Strata\n"{PY}" "%R:X=C%\\serve\\server.py" --port 8080\n',
    f'"{PY}" "{SRV}" --config "%CFG:~1%"\n',
    f'setlocal enabledelayedexpansion\nset "PY={PY}"\n"!PY!" "{SRV}"\n',
    f'set "C=!X!"\n"{PY}" "{SRV}" --config %C%\n',
    f'set "A=%B:~2%"\n"{PY}" "{SRV}" --port 8080 %A%\n',
    f'set "X=%PATH:~0,3%"\necho %X% !Y!\n"{PY}" "{SRV}" --port 8310\n',
    # --- -X keys
    *[f'"{PY}" {form} "{SRV}" --port 8320\n' for k in ("utf8", "utf8=0", "importtime=2", "dev", "no_debug_ranges",
                                                    " UTF8 =1")
      for form in (f"-X {k}" if " " not in k else f'-X "{k}"', f'"-X{k}"')],
    *[f'"{PY}" -X "{k}" "{SRV}"\n' for k in ("presite=evil", "pycache_prefix=C:\\x", "tracemalloc", "gil=0", "=utf8")],
    *[f'"{PY}" "-X{k}" "{SRV}"\n' for k in ("presite=evil", "perf", "showrefcount")],
    # --- hosts
    *[f'"{PY}" "{SRV}" {form} --port 8331\n' for h in ("127.0.0.1", "LOCALHOST", "[::1]", "localhost.", "0.0.0.0",
                                                     "::", "192.168.1.20", "my-pc.lan", "::ffff:127.0.0.1", "")
      for form in (f"--host {h}" if h else '--host ""', f"--host={h}")],
    f'"{PY}" "{SRV}" --host 0.0.0.0 --host 127.0.0.1\n',
    f'"{PY}" "{SRV}" --host\n',
    f'"{PY}" "{SRV}" --port\n',
    f'"{PY}" "{SRV}" --config\n',
    # --- ports
    *[f'"{PY}" "{SRV}" --port {p}\n' for p in ('" 80 "', "+80", "-80", "0", "65535", "65536", "8_080", "8__080",
                                               "_80", "80_", "0080", "1e3", "99999999999999999999999", '""')],
    *[f'"{PY}" "{SRV}" --port={p}\n' for p in ("8081", "x", "", "00443")],
    # --- realistic Strata launchers
    '@echo off\r\nsetlocal\r\ncd /d "%~dp0"\r\nset PY=%~dp0.venv\\Scripts\\python.exe\r\nif not exist "%PY%" (\r\n'
    '  echo Run SETUP.bat first.\r\n  pause\r\n  exit /b 1\r\n)\r\ntitle Strata - iq3_s\r\n'
    '"%PY%" -u serve\\server.py --engine strata --config strata-a.json --port 8080 --open\r\n'
    'if errorlevel 1 pause\r\n',
    '@echo off\r\ncd /d "%~dp0"\r\nset "PY=.venv\\Scripts\\python.exe"\r\n"%PY%" -u serve\\server.py --config cfg.json '
    '--port 9931 --open\r\nendlocal\r\n',
    '@ECHO OFF\nCD /D "%~DP0"\nCALL ".venv\\Scripts\\python.exe" "serve\\server.py" --CONFIG x.json --port 8080\n',
    '@echo off\nchdir /d %STRATA%\n%STRATA%\\.venv\\Scripts\\python serve\\server.py --port %PORTX% '
    '--config "%USERPROFILE%\\c.json"\n',
    '@echo off\npushd %~dp0\n.venv\\Scripts\\python.exe serve\\server.py --config=strata-b.json\npopd\n',
    '@echo off\n:start\npython serve\\server.py\n',
    '@echo off\n:: python serve\\server.py\nrem\tpython\nREM. x\nrem:x\nremark python serve\\server.py\n',
    '@echo off\r\n@@  @python serve\\server.py --port 1\r\n',
    "set\nset /a X=1\nset /p Y=prompt\nset \"Q=a\"b\" c\"\nset Z  = 1\npython serve\\server.py --port %Q%\n",
    'set "Q=a"b" c"\npython serve\\server.py --host %Q%\n',
    "set A=%MIXED%\npython serve\\server.py --port %A%\n",
    "set cd=C:\\Fake\npython serve\\server.py --config %CD%\\x.json\n",
    "SET port=8444\npython serve\\server.py --port %Port%\n",
    "python serve\\server.py --port %PORTX% %UNDEFINED_ZZ%--host=10.1.2.3\n",
    "python serve\\server.py ^& echo x\n",
    "python serve\\server.py \"--port\" 8445 ^\n",
    "python serve\\server.py ^\r\n\r\n--port 8446\n",
    "python serve\\server.py ^^\n--port 8447\n",
    "python ^\n",
    'echo off & "C:\\Strata\\.venv\\Scripts\\python.exe" serve\\server.py | more\n',
    "cd /d C:\\Strata && python serve\\server.py --port 8448 && echo done\n",
    "cd C:\\Strata\\sub\\..\npython serve\\server.py\n",
    "cd\npython serve\\server.py\n",
    "cd/d D:\\Engines\\Strata-9\npython serve\\server.py\n",
    'cd"D:\\Engines\\Strata-9"\npython serve\\server.py\n',
    "cdx D:\\y\npython serve\\server.py\n",
    "pushd \\\\server\\share\npython serve\\server.py\n",
    "goto:eof\npython serve\\server.py\n",
    "python serve\\server.py\ngoto end & python serve\\server.py\n",
    "python serve\\server.py\nexit & python serve\\server.py\n",
    "python serve\\server.py\necho x && goto :eof\npython serve\\server.py --port 2\n",
    "python serve\\server.py\nver && exit /b\npython serve\\server.py --port 3\n",
    "(echo a) & python serve\\server.py\n",
    "if 1==1 (echo a) & python serve\\server.py\n",
    "else python serve\\server.py\n",
    "ifx python serve\\server.py\n",
    "for/f %%a in (x) do echo\npython serve\\server.py\n",
    "echo (\npython serve\\server.py\n",
    "echo ( & python serve\\server.py\n",
    "(echo a\npython serve\\server.py\n",
    ")\npython serve\\server.py\n",
    "call:label\npython serve\\server.py\n",
    "call  :label\npython serve\\server.py\n",
    "call python serve\\server.py --port 8449\n",
    "call call start \"\" call python serve\\server.py\n",
    "start/b python serve\\server.py\n",
    "startx python serve\\server.py\n",
    "python -u -X utf8 serve\\server.py --port 8450 --open --open\n",
    "python serve/server.py --port 8451\n",
    "python SERVE\\SERVER.PY --port 8452\n",
    "python x\\serve\\server.py\n",
    "python serveXserver.py\n",
    "python \"serve\\server.py\" \"--config\" \"a b.json\" --host \"my pc\"\n",
    'python serve\\server.py --config "C:\\Strata\\cfg.txt"\n',
    "python serve\\server.py --config strata-bom.json\n",
    "python serve\\server.py --config strata-blank.json\n",
    "python serve\\server.py --config strata-list.json\n",
    "python serve\\server.py --config strata-bad.json\n",
    "python serve\\server.py --config strata-cloud.json\n",
    "python serve\\server.py --config strata-big.json\n",
    "python serve\\server.py --config dir.json\n",
    "python serve\\server.py --config strata-missing.json\n",
    "python serve\\server.py --config ..\\Strata\\.\\strata-a.json --config strata-b.json\n",
    "python serve\\server.py --config= --port=\n",
    "python.EXE serve\\server.py\n",
    "PYTHON3.12W serve\\server.py\n",
    "python3.12.1.exe serve\\server.py\n",
    "python3.exe serve\\server.py\n",
    "pyw.exe serve\\server.py\n",
    "py serve\\server.py\n",
    "py -3.12 serve\\server.py\n",
    "pyt serve\\server.py\n",
    "python.exe.bat serve\\server.py\n",
    "C:/Python312/python serve\\server.py\n",
    "\\Python312\\python serve\\server.py\n",
    "C:python serve\\server.py\n",
    'python "C:\\Strata\\serve\\server.py" "--log=C:\\x"\n',
    # --- unicode near the matchers
    "\u017fet X=1\npython serve\\server.py --port 8453\n",
    "SET\u00a0P=8454\npython serve\\server.py --port %P%\n",
    "\u0130f 1==1 python serve\\server.py\n",
    "python serve\\server.py\n\u0131f x goto y\n",
    "go\u212a\u212ao x\npython serve\\server.py\n",
    "c\u0430ll :x\npython serve\\server.py\n",
    "pyth\u00f6n serve\\server.py\n",
    "python serve\\server.py --port \u20038080\u3000\n",
    "python serve\\server.py\u3000--port 8455\n",
    "\u2028python serve\\server.py\n",
    "\x1cpython serve\\server.py\n",
    "python serve\\server.py --host [::ffff:7f00:1]\n",
    "python serve\\server.py --host \u0131ocalhost\n",
    "python serve\\server.py --host 127.0.0.1%eth0\n",
    "python serve\\server.py --host ::1%1\n",
    "python serve\\server.py --host 1:2:3:4:5:6:7::\n",
    "python serve\\server.py --host 0:0:0:0:0:0:0:1\n",
    "python serve\\server.py --host 0::0:0:0:0:0:0:1\n",
    "python serve\\server.py --host 127.000.0.1\n",
    "python serve\\server.py --host 127.0.0.256\n",
    # --- safe mode: hostile paths
    f'"\\\\{EVIL}\\share\\python.exe" "{SRV}" --config "{S}\\strata-a.json"',
    f'"//{EVIL}/share/python.exe" "{SRV}"',
    f'"\\\\?\\UNC\\{EVIL}\\share\\python.exe" "{SRV}"',
    f'"\\\\.\\{EVIL}\\python.exe" "{SRV}"',
    f'"\\??\\UNC\\{EVIL}\\share\\python.exe" "{SRV}"',
    f'"\\\\{EVIL}\\share\\python" "{SRV}"',
    f'cd /d "\\\\{EVIL}\\share"\r\npython "{SRV}"',
    f'start "" /D "\\\\{EVIL}\\share" python "{SRV}"',
    f'"{PY}" "{SRV}" --config "\\\\{EVIL}\\share\\c.json"',
    f'"{PY}" "{SRV}" --config=//{EVIL}/share/c.json',
    f'"{PY}" "{SRV}" --config "\\\\?\\UNC\\{EVIL}\\s\\c.json"',
    f'"{PY}" "{SRV}" --config "{S}\\strata-a.json" --log-file=\\\\{EVIL}\\share\\x.log',
    f'"{PY}" -X pycache_prefix=\\\\{EVIL}\\s "{SRV}"',
    f'"{PY}" -X utf8 "{SRV}" --x=E:\\y --z=e::q',
    f'"{PY}" -W d::Warning "{SRV}"',
    f'"{PY}" -W e::Warning "{SRV}" --z=q::x',
    f'"{PY}" "\\\\{EVIL}\\share\\serve\\server.py"',
    f'"{S}\\CON\\{EVIL}\\python.exe" "{SRV}"',
    f'"{S}\\lpt\u00b9.txt\\python.exe" "{SRV}"',
    f'"{S}\\Com9 .x\\python.exe" "{SRV}"',
    f'"{S}\\conin$\\python.exe" "{SRV}"',
    f'"{S}\\nul\u212a\\python.exe" "{SRV}"',
    f'"{S}\\clo\u212a$\\python.exe" "{SRV}"',
    f'"E:\\{EVIL}\\python.exe" "{SRV}"',
    f'"{PY}" "{SRV}" --config "E:\\{EVIL}\\c.json"',
    f'"{PY}" "E:\\Strata\\serve\\server.py"',
    f'"{PY}" "{SRV}" --config "{S}\\cfg.txt"',
    f'"{PY}" "{SRV}" --config "{S}\\a*.json"',
    f'"{PY}" "{SRV}" --config "{S}\\a.json:stream"',
    f'"{PY}" "{SRV}" "x\x00y"',
    'cd /d relative\npython serve\\server.py',
    'cd /d E:\\\npython serve\\server.py',
    "python serve\\server.py --config strata-a.json\n",
    'cd /d D:\\Engines\\Strata-9\n.venv\\Scripts\\python serve\\server.py --config cfg\\m.json\n',
]

BATS = [S + r"\run-x.bat", r"C:\Users\me\Desktop\go.bat"]
OTHER_BATS = ["run-rel.bat", r"\\evilhost\share\run.bat", r"E:\Strata\run-e.bat", S + r"\CON\run.bat",
              "D:/Engines/Strata-9/run-iq3_s.bat", S + r"\run-.bat", r"C:\Strata\RUN-Swift.BAT"]

PATHS = ["", "C:\\", "C:\\x", "c:/x/y", "C:", "C:x", "\\x", "\\\\h\\s\\x", "//h/s/x", "\\\\?\\C:\\x", "\\??\\C:\\x",
         "\\\\.\\pipe\\x", "E:\\x", "Z:\\share", "1:\\x", "C:\\a:b", "C:\\a?", "C:\\a*", 'C:\\a"b', "C:\\a<b",
         "C:\\a|b", "C:\\x\x00y", "C:\\CON", "C:\\con.txt", "C:\\x\\Con .txt", "C:\\x\\conout$", "C:\\COM1",
         "C:\\com\u00b2", "C:\\com10", "C:\\lpt0.x.y", "C:\\aux\\x", "C:\\x\\nul.", "C:\\x\\CLOCK$", "C:\\clock",
         "C:\\x\\.\\..\\y", "C:\\\u0130\\x", "C:\\con\u0131n$", "C:\\x\\cloc\u212a$",
         "d:\\Engines", "C:\\Strata\\.venv\\Scripts\\python",
         "python3.12.EXE", "pythonw", "PYW.exe", "py", "python.bat", "x/python.exe", "C:\\py\\notpython.exe",
         ".bashrc", "a.b.c", "..", "x\\.y", "C:\\x.y\\z", "...a", "D:rel\\x", "c:\\other"]

HOSTS = ["127.0.0.1", "localhost", "LOCALHOST", " localhost. ", "::1", "[::1]", "[::1", "127.1.2.3", "127.0.0.01",
         "127.256.0.1", "127.0.0", "0.0.0.0", "::", "::ffff:127.0.0.1", "::ffff:7f00:1", "::ffff:10.0.0.1",
         "0:0:0:0:0:0:0:1", "0000:0000:0000:0000:0000:0000:0000:0001", "00000::1", "::1%eth0", "::1%", "::1%a%b",
         "1::", ":1", "1:", "::1::", "1:2:3:4:5:6:7:8", "1:2:3:4:5:6:7::", "1:2:3:4:5:6:7:8:9", "1::2:3:4:5:6:7:8",
         "::127.0.0.1", "::0.0.0.1", "127.0.0.1/8", "::1/128", "192.168.1.20", "my-pc", "", "  ", "[]", "[[::1]]",
         "localhost.evil", "\u0131ocalhost", "LOCALHOST\u2003", "\u0661\u0662\u0667.0.0.1", "::" + "0:" * 20 + "1",
         "0:0:0:0:0:0:0:0:1"]

LINES = ['a "b & c" & d > out.txt 2>&1 | e', "a > out.txt b 2>&1 c >>x d", "a ^\r\n b\r\r\nc^^\nd",
         r'"a b" c "d\\" e', r'x "say \"hi\"" ""', "x 2>nul & y 12>z w 3>> q", "a^&b ^| c | d || e && f & g",
         "(a) & (b (c)) ^) d", 'x >"a b" y <"c" z', "x > ^&y z", "x 2>&1 3>&", "a\tb\t\"c\td\"",
         'a\\\\\\"b c\\\\\\\\"d e"', "x>>y>z<w", "x 1>y", "x a1>y", "\r\r\r", "^", "a^", "a ^\n^\nb", "",
         "\"unterminated & x", "a||||b", "x >", "x > \"y", "x \u3000y", "r\u00e9sum\u00e9 > \u00e9t\u00e9 z"]

EXPANDS = ["%~dp0x %~nx0 %~f0 %NOPE_ZZ% 100%% %*", "%~1|%~f2|%3|%~dpnx9|%~dp0", "%A:~1,2%|%B:x=y%|%%",
           "%~d0|%~p0|%~n0|%~x0|%~dpnx0|%~DPF0|%~0|%~a0|%~zZ0|%0", "%STRATA%\\x %strata% %Path% %a% %A%",
           "%CD%|%cd%|%MIXED%|%%PORTX%%", "%~", "%~x", "50%", "%a", "a%b%c%d", "%\u00df%|%\u017f%",
           "%~dp0%~dp0", "%%%", "%%%%", "100%%%PORTX%%%", "%a\rb%", "%a b%", "%~\u00e90"]
EXPAND_BATS = [r"C:\d\run.bat", r"C:\run", r"\\srv\share\x\run.me.bat", "run.bat", r"C:\d.x\.bat", "C:run.bat"]


def info_dict(lb, info):
    return {"bat_path": info.bat_path, "argv": list(info.argv), "cwd": info.cwd, "strata_dir": info.strata_dir,
            "port": info.port, "config_path": info.config_path, "model_name": info.model_name, "host": info.host,
            "exposed": info.exposed, "endpoint_url": info.endpoint_url, "bat_name": info.bat_name,
            "summary": info.summary(),
            "missing": [lb.missing_files(info, safe=False), lb.missing_files(info, safe=True)]}


def parse_case(lb, world_name, text, bat, safe):
    try:
        out = {"ok": info_dict(lb, lb.parse_bat_text(text, bat, safe=safe))}
    except lb.LauncherError as exc:
        out = {"err": str(exc)}
    return {"world": world_name, "bat": bat, "text": text, "safe": safe, "out": out}


def glue_cases(lb, infos):
    cases = []
    for info in infos:
        v = lb.config_values(info)
        sdir = info.strata_dir
        rel = info.bat_path[len(sdir) + 1:] if info.bat_path.lower().startswith(sdir.lower() + "\\") else "x.bat"
        cfgs = [
            {},
            dict(v),
            {"strata_dir": sdir, "launcher_bat": rel, "launch_cmd": v["launch_cmd"], "port": v["port"],
             "endpoint_url": v["endpoint_url"], "model_name": v["model_name"], "user_whitelist": ["x.exe"]},
            {**v, "port": float(v["port"])},
            {**v, "port": str(v["port"])},
            {**v, "launcher_bat": info.bat_path.upper()},
            {**v, "launcher_bat": "  " + info.bat_path + "  "},
            {**v, "launch_cwd": "", "strata_dir": info.cwd},
            {**v, "launch_cwd": None},
            {**v, "launch_cmd": v["launch_cmd"][:-1]},
            {**v, "model_name": v["model_name"] + " "},
            {"launcher_bat": ""},
            {"launcher_bat": "x.bat"},
            {"launcher_bat": "x.bat", "strata_dir": "  C:\\S  "},
            {"launcher_bat": 5, "strata_dir": "C:\\S"},
            {"launcher_bat": 2.5, "strata_dir": True},
            {"launcher_bat": False, "strata_dir": "C:\\S"},
            {"launcher_bat": "..\\y\\run.bat", "strata_dir": "C:\\S\\sub"},
            {"launcher_bat": "D:run.bat", "strata_dir": "C:\\S"},
            {"launcher_bat": "\\\\h\\s\\run.bat"},
        ]
        if info.port == 1:
            cfgs.append({**v, "port": True})
        for cfg in cfgs:
            applied = lb.apply_to_config(json.loads(json.dumps(cfg)), info)
            cases.append({"info": info_dict(lb, info), "cfg": cfg,
                          "out": {"configured_bat": lb.configured_bat(cfg), "same_launch": lb.same_launch(cfg, info),
                                  "values": v, "applied": applied, "same_after": lb.same_launch(applied, info)}})
    return cases


def decode_cases(lb):
    raws = [b"", b"plain", b"\xef\xbb\xbfbom", "caf\u00e9 \u20ac".encode("utf-8"), b"caf\xe9 \x80\x81\x9d\xff",
            b"\xef\xbb\xbf\xe9", b"\xed\xa0\x80", b"a\r\nb\x00c"]
    out = []
    for raw in raws:
        with mock.patch.object(lb, "open", lambda p, m="r", raw=raw, **kw: io.BytesIO(raw),
                               create=True):
            out.append({"raw": list(raw), "out": lb.read_bat_text("x.bat")})
    return out


def generate():
    import launcher_bat as lb

    worlds = {n: World(d) for n, d in WORLDS.items()}
    data = {"worlds": WORLDS, "parse": [], "lines": [], "expand": [], "paths": [], "hosts": [], "model_name": [],
            "glue": [], "decode": [], "cp1252": locale.getencoding() == "cp1252"}
    infos = []
    for wname, world in worlds.items():
        texts = TEXTS if wname == "main" else TEXTS[::3]
        with inside(world, lb):
            for text in texts:
                for bat in BATS if wname == "main" else BATS[:1]:
                    for safe in (False, True):
                        case = parse_case(lb, wname, text, bat, safe)
                        data["parse"].append(case)
                        if wname == "main" and not safe and "ok" in case["out"] and len(infos) < 12 \
                                and bat == BATS[0] and text.count("\n") < 4:
                            infos.append(lb.parse_bat_text(text, bat))
            if wname == "main":
                data["glue"] = glue_cases(lb, infos)
                for bat in OTHER_BATS:
                    extra = ["python serve\\server.py\n", "%~dp0python serve\\server.py\n"]
                    for text in TEXTS[:4] + TEXTS[-3:] + extra:
                        for safe in (False, True):
                            data["parse"].append(parse_case(lb, wname, text, bat, safe))
                for s in EXPANDS:
                    for bat in EXPAND_BATS:
                        for variables, cwd in (({}, r"C:\d"), ({"A": "abc", "PORTX": "local"}, r"D:\c")):
                            data["expand"].append({"s": s, "bat": bat, "vars": variables, "cwd": cwd,
                                                   "out": lb.expand_vars(s, bat, variables, cwd)})
                for p in PATHS:
                    data["paths"].append({"path": p, "out": [lb.unsafe_path_reason(p), lb.is_local_fixed_path(p),
                                                             lb._is_python(p), ntpath.join("C:\\Base", p),
                                                             list(ntpath.splitext(p)), list(ntpath.splitdrive(p))]})
                for cfg in [None, ""] + [S + "\\" + n for n in (
                        "strata-a.json", "strata-b.json", "strata-c.json", "strata-bom.json", "strata-blank.json",
                        "strata-list.json", "strata-bad.json", "strata-cloud.json", "strata-big.json", "dir.json",
                        "cfg.txt", "strata-.json", "STRATA-Q.JSON", "strata-missing.json", "strata-x.json")] \
                        + [r"\\evilhost\s\strata-e.json", r"E:\strata-e.json", r"D:\Engines\Strata-9\cfg\m.json"]:
                    for bat in (S + r"\run-x.bat", S + r"\run-.bat", r"C:\RUN-a.b.bat", r"C:\go"):
                        for safe in (False, True):
                            data["model_name"].append({"config": cfg, "bat": bat, "safe": safe,
                                                       "out": lb.model_name_for(cfg, bat, safe=safe)})
    for text in TEXTS:
        for line in lb.logical_lines(text) + [text]:
            data["lines"].append(line)
    seen = set()
    lines = []
    for s in LINES + data["lines"]:
        if s not in seen:
            seen.add(s)
            lines.append({"s": s, "out": {"logical": lb.logical_lines(s), "tokens": lb.tokenize(s),
                                          "split": [list(x) for x in lb._split(s)],
                                          "split_keep": [list(x) for x in lb._split(s, keep_parens=True)],
                                          "commands": lb.split_commands(s)}})
    data["lines"] = lines
    data["hosts"] = [{"host": h, "out": lb.is_loopback_host(h)} for h in HOSTS]
    data["decode"] = decode_cases(lb)
    return data
