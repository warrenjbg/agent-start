"""Golden data for crates/core/src/updater.rs: the pure parts of updater.py (versions, due(), the URL policy, the
release listing -> 'newer' / 'unsigned' / 'current' / 'error', the .sig outcome, cleanup names, installer argv).

updater._check runs against a FAKE opener that answers from a dict: nothing is fetched, no port is contacted, no
file is written. The release keys are throwaway seed keys (update_sig.PUBLIC_KEYS is swapped for the run, restored
after); the real release keys are never read.
"""
from __future__ import annotations

import hashlib
import io
import json
import os
import sys
import urllib.error

NAME = "updater"
sys.path.insert(0, os.path.dirname(__file__))


class _Resp:
    def __init__(self, url: str, status: int, body: bytes, length):
        self.status, self._b, self.length, self._url = status, io.BytesIO(body), length, url

    def read1(self, n):
        return self._b.read(n)

    read = read1

    def geturl(self):
        return self._url

    def __enter__(self):
        return self

    def __exit__(self, *a):
        return False


def _fake_opener(routes: dict):
    class Op:
        def open(self, req, timeout=None):
            url = req.full_url
            r = routes.get(url)
            if r is None:
                raise urllib.error.HTTPError(url, 404, "nf", {}, None)
            if r.get("reset"):
                raise ConnectionResetError("reset")
            st = r.get("status", 200)
            if st != 200:
                raise urllib.error.HTTPError(url, st, "x", {}, None)
            body = r["body"]
            return _Resp(url, 200, body, r.get("clen", len(body)))
    return lambda hosts: Op()


def generate():
    import update_sig as S
    import updater as U
    import golden_update_sig as G

    d = {"versions": [], "newer": [], "due": [], "url_ok": [], "expected_url": [], "check": [], "sig_outcome": [],
         "cleanup": [], "safe_name": [], "cmd_path": [], "transient": []}

    vs = ["v1.10.0", "1.6.0", "V2", "1", "1.2.3.4", "1.2.3.4.5", " 1.2 ", "\t1.2\n", "v 1.2", "vv1", "1234567",
          "123456", "01.002", "", "banana", "1..2", "1.", ".1", "1.2a", "1.2\x1c", "\x0b1.2\x0c", "\u0661.2",
          "1.2\u00a0", "1,2", "-1", "+1", "1_000"]
    for v in vs:
        try:
            out = list(U.parse_version(v))
        except ValueError:
            out = None
        d["versions"].append([v, out])
    for a in ("1.10.0", "1.9.0", "v1.6.1", "1.6.0", "v1.6.0", "1.6", "1.6.0.1", "2.0.0", "1.99.99", "banana", "0"):
        for b in ("1.9.0", "1.6.0", "1.6", "banana", "2", "0.0.0.1"):
            d["newer"].append([a, b, U.is_newer(a, b)])
    now = 1_000_000_000.0
    for last, nw, iv in ((None, now, 86400), (now - 10, now, 86400), (now - 23 * 3600, now, 86400),
                         (now - 86400, now, 86400), (now + 3600, now, 86400), (now - 61, now, 60),
                         (now - 59, now, 60), (now - 3660, now, 3600), (now - 600, now, 3600),
                         (float("nan"), now, 86400), (float("inf"), now, 86400), (float("-inf"), now, 86400),
                         (now - 10, float("nan"), 86400), (now - 10, float("inf"), 86400), (now, now, 0),
                         (now, now, 86400), (-5.0, 0.0, 1)):
        enc = lambda x: None if x is None else (x if x == x and abs(x) != float("inf") else str(x))  # noqa: E731
        d["due"].append([enc(last), enc(nw), iv, U.due(last, nw, iv)])

    urls = ["https://github.com/a", "https://github.com:443/a", "https://GitHub.com/a", "HTTPS://github.com/a",
            "https://github.com:8443/a", "https://github.com:80/a", "https://github.com:99999/a",
            "https://github.com:abc/a", "https://github.com:/a", "http://github.com/a", "ftp://github.com/a",
            "https://user:pw@github.com/a", "https://user@github.com/a", "https://evil.com/a",
            "https://github.com.evil.com/a", "http://127.0.0.1:5555/a", "https://127.0.0.1:5555/a",
            "http://localhost:5555/a", "", "not a url", "https://github.com", "https://github.com?x", "https://github.com#x",
            "https:github.com/a", "//github.com/a", "https:///a", "https://github.com:0443/a", "https://[::1]/a",
            "https://objects.githubusercontent.com/x", "https://release-assets.githubusercontent.com/x?sig=1",
            "https://api.github.com/repos/x", "http://127.0.0.1/a", "http://127.0.0.1:0/a", "https://github.com.:443/a"]
    for allow_local in (False, True):
        U._ALLOW_LOCAL_HTTP_FOR_TESTS = allow_local
        hosts = {"github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com",
                 "127.0.0.1", "localhost"}
        for u in urls:
            d["url_ok"].append([u, allow_local, sorted(hosts), U._url_ok(u, hosts)])
    U._ALLOW_LOCAL_HTTP_FOR_TESTS = False
    for tag, name in (("v9.9.0", "AgentStart-Setup-9.9.0.exe"), ("9.9.0", "AgentStart-Setup-9.9.0.exe"),
                      ("V1", "AgentStart-Setup-1.exe"), ("v9.9.0/../x", "AgentStart-Setup-9.9.0.exe"),
                      ("v9.9.0", "../AgentStart-Setup-9.9.0.exe"), ("latest", "AgentStart-Setup-1.exe"),
                      ("v1.2.3.4.5", "AgentStart-Setup-1.exe"), ("v9.9.0\n", "AgentStart-Setup-9.9.0.exe"),
                      ("v9.9.0", "AgentStart-Setup-9.9.0.exe\n"), ("v1", "AgentStart-Setup-01.exe")):
        d["expected_url"].append([tag, name, U._expected_asset_url(tag, name)])

    # ---- the release listing, production URLs, fake opener
    seed, stranger, backup = G.SEEDS["a"], G.SEEDS["b"], G.SEEDS["c"]
    pub = G._key(S, seed)[2]
    keysets = {"none": (), "signed": (G._key(S, backup)[2], pub)}
    repo, base = U.REPO, U._DOWNLOAD_BASE
    sha = hashlib.sha256(b"body").hexdigest()

    def canon(tag, name):
        return f"{base}/{repo}/releases/download/{tag}/{name}"

    def rel(tag="v9.9.0", name=None, size=60000, digest=f"sha256:{sha}", extra=(), **top):
        ver = tag.lstrip("vV")
        name = name or f"AgentStart-Setup-{ver}.exe"
        a = {"name": name, "size": size, "state": "uploaded", "browser_download_url": canon(tag, name)}
        if digest is not None:
            a["digest"] = digest
        return {"tag_name": tag, "draft": False, "prerelease": False,
                "html_url": f"https://github.com/{repo}/releases/tag/{tag}", "assets": [*extra, a], **top}

    def sig_for(by=seed, version="9.9.0", size=60000, sha256=sha, ns="agent-start-release", name=None):
        name = name or f"AgentStart-Setup-{version}.exe"
        return G._sshsig(S, by, S.manifest(repo, version, name, size, sha256), ns)

    def sig_asset(text, **over):
        a = {"name": "AgentStart-Setup-9.9.0.exe.sig", "size": len(text.encode("latin-1")), "state": "uploaded",
             "browser_download_url": canon("v9.9.0", "AgentStart-Setup-9.9.0.exe") + ".sig"}
        a.update(over)
        return a

    good = sig_for()
    sig_url = canon("v9.9.0", "AgentStart-Setup-9.9.0.exe") + ".sig"
    a0 = rel()["assets"][0]
    cases = [
        ("newer, no keys", rel(), "1.6.0", "none", None),
        ("same version", rel(tag="v1.6.0"), "1.6.0", "none", None),
        ("older", rel(tag="v1.5.9"), "1.6.0", "none", None),
        ("1.10 over 1.9", rel(tag="v1.10.0"), "1.9.0", "none", None),
        ("same, no assets", {**rel(tag="v1.6.0"), "assets": []}, "1.6", "none", None),
        ("leading zeros in the tag", rel(tag="v09.9.0", name="AgentStart-Setup-9.9.0.exe"), "1.6.0", "none", None),
        ("upper digest", rel(digest=f"SHA256:{sha.upper()}"), "1.6.0", "none", None),
        ("digest with spaces", rel(digest=f"sha256: {sha} "), "1.6.0", "none", None),
        ("no digest", rel(digest=None), "1.6.0", "none", None),
        ("md5 digest", rel(digest="md5:abcd"), "1.6.0", "none", None),
        ("short sha", rel(digest="sha256:" + "ab" * 31), "1.6.0", "none", None),
        ("prerelease", {**rel(), "prerelease": True}, "1.6.0", "none", None),
        ("draft", {**rel(), "draft": True}, "1.6.0", "none", None),
        ("draft is a string", {**rel(), "draft": "false"}, "1.6.0", "none", None),
        ("draft 0", {**rel(), "draft": 0}, "1.6.0", "none", None),
        ("draft empty list", {**rel(), "draft": []}, "1.6.0", "none", None),
        ("missing asset", {**rel(), "assets": []}, "1.6.0", "none", None),
        ("assets a dict", {**rel(), "assets": {"x": 1}}, "1.6.0", "none", None),
        ("wrong name", rel(name="AgentStart-Setup-9.8.0.exe"), "1.6.0", "none", None),
        ("junk tag", rel(tag="latest"), "1.6.0", "none", None),
        ("tag with space", {**rel(), "tag_name": " v9.9.0"}, "1.6.0", "none", None),
        ("tag number", {**rel(), "tag_name": 9}, "1.6.0", "none", None),
        ("zero size", rel(size=0), "1.6.0", "none", None),
        ("string size", rel(size="1234"), "1.6.0", "none", None),
        ("float size", rel(size=1234.0), "1.6.0", "none", None),
        ("bool size", rel(size=True), "1.6.0", "none", None),
        ("too big", rel(size=U.MAX_INSTALLER_BYTES + 1), "1.6.0", "none", None),
        ("at max", rel(size=U.MAX_INSTALLER_BYTES), "1.6.0", "none", None),
        ("state new", {**rel(), "assets": [{**a0, "state": "new"}]}, "1.6.0", "none", None),
        ("no state", {**rel(), "assets": [{k: v for k, v in a0.items() if k != "state"}]}, "1.6.0", "none", None),
        ("foreign host", {**rel(), "assets": [{**a0, "browser_download_url": "https://evil.example.com/a.exe"}]},
         "1.6.0", "none", None),
        ("foreign repo", {**rel(), "assets": [{**a0, "browser_download_url":
                                               f"{base}/evil/agent-start/releases/download/v9.9.0/{a0['name']}"}]},
         "1.6.0", "none", None),
        ("query", {**rel(), "assets": [{**a0, "browser_download_url": a0["browser_download_url"] + "?x=1"}]},
         "1.6.0", "none", None),
        ("http", {**rel(), "assets": [{**a0, "browser_download_url":
                                       a0["browser_download_url"].replace("https", "http", 1)}]},
         "1.6.0", "none", None),
        ("two assets, first wins", {**rel(), "assets": [{**a0, "size": 77}, a0]}, "1.6.0", "none", None),
        ("asset not a dict first", {**rel(), "assets": ["x", 5, None, a0]}, "1.6.0", "none", None),
        ("foreign page", {**rel(), "html_url": "https://evil.example.com/"}, "1.6.0", "none", None),
        ("no page", {k: v for k, v in rel().items() if k != "html_url"}, "1.6.0", "none", None),
        ("JSON list", [rel()], "1.6.0", "none", None),
        ("junk current", rel(), "banana", "none", None),
        # ---- with keys
        ("signed ok", rel(extra=[sig_asset(good)]), "1.6.0", "signed", {sig_url: {"body": good.encode()}}),
        ("signed sha256", rel(extra=[sig_asset(sig_for().replace("x", "x"))]), "1.6.0", "signed",
         {sig_url: {"body": good.encode()}}),
        ("no .sig asset", rel(), "1.6.0", "signed", {}),
        ("stranger", rel(extra=[sig_asset(sig_for(by=stranger))]), "1.6.0", "signed",
         {sig_url: {"body": sig_for(by=stranger).encode()}}),
        ("replay 9.8.0", rel(extra=[sig_asset(sig_for(version="9.8.0"))]), "1.6.0", "signed",
         {sig_url: {"body": sig_for(version="9.8.0").encode()}}),
        ("other size", rel(extra=[sig_asset(sig_for(size=60001))]), "1.6.0", "signed",
         {sig_url: {"body": sig_for(size=60001).encode()}}),
        ("namespace file", rel(extra=[sig_asset(sig_for(ns="file"))]), "1.6.0", "signed",
         {sig_url: {"body": sig_for(ns="file").encode()}}),
        ("junk sig", rel(extra=[sig_asset("hello")]), "1.6.0", "signed", {sig_url: {"body": b"hello"}}),
        ("non-ascii sig", rel(extra=[sig_asset("\xff\xfe" * 40)]), "1.6.0", "signed",
         {sig_url: {"body": b"\xff\xfe" * 40}}),
        ("sig url elsewhere", rel(extra=[sig_asset(good, browser_download_url=f"{base}/elsewhere.sig")]), "1.6.0",
         "signed", {f"{base}/elsewhere.sig": {"body": good.encode()}}),
        ("sig not uploaded", rel(extra=[sig_asset(good, state="new")]), "1.6.0", "signed",
         {sig_url: {"body": good.encode()}}),
        ("sig too large", rel(extra=[sig_asset(good, size=S.MAX_SIG_BYTES + 1)]), "1.6.0", "signed",
         {sig_url: {"body": good.encode()}}),
        ("sig size 0", rel(extra=[sig_asset(good, size=0)]), "1.6.0", "signed", {sig_url: {"body": good.encode()}}),
        ("sig size bool", rel(extra=[sig_asset(good, size=True)]), "1.6.0", "signed",
         {sig_url: {"body": good.encode()}}),
        ("sig longer than listed", rel(extra=[sig_asset(good, size=len(good) - 5)]), "1.6.0", "signed",
         {sig_url: {"body": good.encode()}}),
        ("sig shorter, no length", rel(extra=[sig_asset(good, size=len(good) + 5)]), "1.6.0", "signed",
         {sig_url: {"body": good.encode(), "clen": 0}}),
        ("sig ends before its length", rel(extra=[sig_asset(good)]), "1.6.0", "signed",
         {sig_url: {"body": good.encode()[:100], "clen": len(good)}}),
        ("sig 404", rel(extra=[sig_asset(good)]), "1.6.0", "signed", {sig_url: {"status": 404}}),
        ("sig 403", rel(extra=[sig_asset(good)]), "1.6.0", "signed", {sig_url: {"status": 403}}),
        ("sig 500", rel(extra=[sig_asset(good)]), "1.6.0", "signed", {sig_url: {"status": 500}}),
        ("sig 503", rel(extra=[sig_asset(good)]), "1.6.0", "signed", {sig_url: {"status": 503}}),
        ("sig 429", rel(extra=[sig_asset(good)]), "1.6.0", "signed", {sig_url: {"status": 429}}),
        ("sig 408", rel(extra=[sig_asset(good)]), "1.6.0", "signed", {sig_url: {"status": 408}}),
        ("sig 425", rel(extra=[sig_asset(good)]), "1.6.0", "signed", {sig_url: {"status": 425}}),
        ("sig reset", rel(extra=[sig_asset(good)]), "1.6.0", "signed", {sig_url: {"reset": True}}),
        ("signed, not newer", rel(tag="v1.0.0"), "1.6.0", "signed", {}),
    ]
    saved_keys, saved_opener = S.PUBLIC_KEYS, U._opener
    api = U.LATEST_API_URL
    try:
        for label, obj, cur, ks, sig_routes in cases:
            S.PUBLIC_KEYS = keysets[ks]
            body = json.dumps(obj).encode()
            routes = {api: {"body": body}, **(sig_routes or {})}
            U._opener = _fake_opener(routes)
            st, info = U.check(cur)
            d["check"].append({"label": label, "body": body.decode(), "current": cur,
                               "keys": [k.hex() for k in keysets[ks]],
                               "sig_routes": {u: {k: (v.decode("latin-1") if isinstance(v, bytes) else v)
                                                  for k, v in r.items()} for u, r in (sig_routes or {}).items()},
                               "status": st, "info": info.__dict__ if info else None})
        for label, body in (("garbage JSON", b"{not json"), ("non-UTF8", b"\xff\xfe\x00"), ("empty", b""),
                            ("number", b"5")):
            S.PUBLIC_KEYS = ()
            U._opener = _fake_opener({api: {"body": body}})
            st, info = U.check("1.6.0")
            d["check"].append({"label": label, "body_hex": body.hex(), "current": "1.6.0", "keys": [],
                               "sig_routes": {}, "status": st, "info": None})
    finally:
        S.PUBLIC_KEYS, U._opener = saved_keys, saved_opener

    for c in (500, 502, 599, 408, 425, 429, 400, 403, 404, 410, 499, 200, 301):
        d["transient"].append([c, U._transient_http(c)])
    names = ["AgentStart-Setup-1.5.0.exe", "AgentStart-Setup-1.6.0.exe", "AgentStart-Setup-1.6.exe",
             "AgentStart-Setup-1.7.0.exe", "AgentStart-Setup-1.6.0.exe.part", "AgentStart-Setup-2.0.0.exe.part",
             "evil.exe", "random.part", "AgentStart-Setup-1.0.0.exe.bak", "agentstart-setup-1.0.0.exe.txt",
             "AgentStart-Setup-1.0.0.exe.part.exe", "AgentStart-Setup-01.0.exe", "AgentStart-Setup-1.2.3.4.5.exe",
             "AgentStart-Setup-.exe", "AgentStart-Setup-1.0.0.EXE", "AgentStart-Setup-1234567.exe",
             "AgentStart-Setup-123456.exe"]
    for cur in ("1.6.0", "banana", "1.6"):
        for n in names:
            m = U._ASSET_RE.match(n)
            if m:
                try:
                    keep = U._cmp(U.parse_version(m.group(1)), U.parse_version(cur)) > 0
                except ValueError:
                    keep = True
                act = "keep" if keep else "remove"
            elif U._PART_RE.match(n):
                act = "part"
            else:
                act = "ignore"
            d["cleanup"].append([n, cur, act])
    for n in names + ["../AgentStart-Setup-9.9.0.exe", "..\\AgentStart-Setup-9.9.0.exe", "C:AgentStart-Setup-9.exe",
                      "AgentStart-Setup-9..9.exe", "AgentStart-Setup-9.9.0.exe\n", "AgentStart-Setup-9.9.0.exe/.."]:
        d["safe_name"].append([n, U._safe_name(n)])
    for p in (r"C:\Users\Some One\AppData\Local\Programs\Agent Start", "C:\\Users\\x\\", "C:\\a b\\", "C:\\",
              "C:\\ ", "Programs\\Agent Start", 'C:\\a" /LOG=C:\\x', "C:\\a\nb", "", "\\\\server\\share\\x",
              "\\x", "C:x", "C:/a/b/../c", "C:\\a\\.\\b", "C:\\a\x1fb", "C:\\a b\\.\\"):
        try:
            out = U._check_cmd_path("x", p)
        except U.UpdateError:
            out = None
        d["cmd_path"].append([p, out])
    return d
