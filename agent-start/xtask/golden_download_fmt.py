"""Golden data for crates/core/src/download_fmt.rs: download_dialog's fmt_free / fmt_amount / fmt_rate / fmt_eta /
fmt_progress and RateMeter."""
from __future__ import annotations

NAME = "download_fmt"
MIB = 1048576
GIB = 1073741824


def generate():
    import download_dialog as dd

    sizes = [None, -1, 0, 1, 524288, 524289, MIB, MIB + MIB // 2, 3 * MIB // 2, 5 * MIB // 2, 922 * MIB,
             GIB - 1, GIB, int(8.45 * GIB), 10 * GIB - 1, 10 * GIB, int(212.5 * GIB), 4000 * GIB]
    amounts = [(0, 0), (0, 1), (5, 10), (MIB // 2, 3 * MIB // 2), (3 * MIB // 2, 5 * MIB // 2), (100 * MIB, 922 * MIB),
               (int(4.6 * GIB), int(12.2 * GIB)), (GIB, GIB), (0, GIB), (GIB - 1, GIB - 1)]
    rates = [None, float("nan"), float("inf"), -1.0, 0.0, 1.0, 512.0, 1536.0, 2560.0, 524288.0, MIB - 1.0,
             float(MIB), 2.45 * MIB, 2.55 * MIB, 10 * MIB - 1.0, 10.0 * MIB, 10.5 * MIB, 41.5 * MIB, 42.5 * MIB,
             1e12]
    etas = [None, float("nan"), float("inf"), -0.1, 0.0, 44.9, 45.0, 89.9, 90.0, 150.0, 210.0, 3569.0, 3570.0,
            3600.0, 3900.0, 3930.0, 86400.0 * 3]
    progress = []
    for d, t in [(0, 0), (-5, 100), (150, 100), (int(4.6 * GIB), int(12.2 * GIB)), (100 * MIB, 922 * MIB),
                 (GIB, GIB), (12345678, 987654321)]:
        for r in (None, 0.0, 1.0, 512.0, 41.0 * MIB, 2.4 * MIB, 1e12):
            progress.append([d, t, r, dd.fmt_progress(d, t, r)])
    meters = [
        [(0.0, 0), (0.5, 100), (1.0, 200), (2.0, 1000), (4.0, 3000), (6.0, 5000), (7.5, 6000), (12.0, 9000)],
        [(0.0, 500), (1.5, 2000), (2.0, 100), (2.5, 300), (4.0, 400)],
        [(0.0, 0), (10.0, 0), (20.0, 50)],
        [(1.0, 10)],
    ]
    meter_out = []
    for steps in meters:
        m = dd.RateMeter()
        out = []
        for t, d in steps:
            m.add(t, d)
            out.append([t, d, m.rate()])
        meter_out.append(out)

    def num(x):
        return None if x is None or x != x or x in (float("inf"), float("-inf")) else x

    return {
        "free": [[s, dd.fmt_free(s)] for s in sizes],
        "amount": [[d, t, dd.fmt_amount(d, t)] for d, t in amounts],
        # NaN / inf cannot go into JSON: they are checked as None (the same "" result) on both sides
        "rate": [[num(r), dd.fmt_rate(r)] for r in rates],
        "eta": [[num(e), dd.fmt_eta(e)] for e in etas],
        "progress": progress,
        "meter": meter_out,
    }
