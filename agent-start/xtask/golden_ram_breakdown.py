"""Golden data for crates/core/src/ram_breakdown.rs: display_name, fmt_mb, scan (group) and breakdown."""
from __future__ import annotations

NAME = "ram_breakdown"
MB = 1048576


def generate():
    import ram_breakdown as rb

    names = ["chrome.exe", "Code.EXE", "  steam.exe ", "C:\\Program Files\\x\\app.exe", "a/b/c.exe", "", "   ",
             ".exe", "notes.exe.exe", "Memory Compression", "System", "dir\\", "Ünïcode.exe", "x.ExE"]
    fmt = [0.0, -5.0, 0.4, 0.5, 1.5, 2.5, 1023.4, 1023.6, 1024.0, 256.0 * 1024 * 0 + 1075.2, 2304.0, 2355.2,
           1126.4, 3686.4, 16998.4, 1e6]
    sets = {
        "basic": ([(10, "chrome.exe", 300 * MB), (11, "chrome.exe", 200 * MB), (12, "Chrome.exe", 900 * MB),
                   (20, "Code.exe", 1200 * MB), (30, "explorer.exe", 150 * MB), (40, "a.exe", 0),
                   (41, "b.exe", -5), (50, "strata.exe", 8000 * MB), (51, "python.exe", 400 * MB)], [50, 51]),
        "many": ([(i, f"app{i % 13}.exe", (i * 37 % 101 + 1) * MB) for i in range(1, 60)], []),
        "ties": ([(1, "b.exe", 100 * MB), (2, "A.exe", 100 * MB), (3, "a.exe", 50 * MB), (4, "c.exe", 100 * MB)], []),
        "empty": ([], [7]),
    }
    cases = []
    for sid, (procs, eng) in sets.items():
        s = rb.scan(eng, procs)
        total = sum(g.mb for g in s.groups)
        bds = []
        for used in (None, 0.0, total, total + 0.4, total + 0.6 + s.engine_mb, total + 5000.0):
            for engine in (None, 0.0, 300.0, -10.0):
                for top in (0, 3, 8):
                    rows = rb.breakdown(s, used, engine, top)
                    bds.append({"used": used, "eng": engine, "top": top,
                                "rows": [[r.kind, r.label, r.mb, r.count, r.rank] for r in rows]})
        cases.append({"id": sid, "procs": [list(p) for p in procs], "engine": eng,
                      "groups": [[g.name, g.mb, g.count] for g in s.groups],
                      "engine_mb": s.engine_mb, "engine_count": s.engine_count, "breakdowns": bds})
    return {"names": [[n, rb.display_name(n)] for n in names],
            "fmt": [[f, rb.fmt_mb(f)] for f in fmt], "cases": cases}
