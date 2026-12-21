"""Golden data for crates/core/src/usage_history.rs: parse_doc + build_doc on hand-written and random documents, a
recorded sequence through UsageHistory (record / add_served / add_energy / begin_session / flush) in a temporary
folder with a fixed clock, EnergyMeter steps, and the days() / totals() views. The local day of every time used is
exported, so the Rust side needs no time zone."""
from __future__ import annotations

import json
import os
import random
import tempfile

NAME = "usage_history"

T0 = 1765800000.0          # 2025-12-15, the fixed "now"


def generate():
    import usage_history as uh
    from engines.base import MetricsSample, RequestSample

    rnd = random.Random(20261215)
    days_of: dict[str, str] = {}

    def day(t):
        days_of[repr(float(t))] = uh.day_key(t)
        return t

    docs = [
        '{"version": 1}', '{"version": 1.0, "days": {}, "recent": []}', '{"version": true}', '{"version": 2}', '[]',
        '{"version": 1, "days": {"2025-12-15": {"m": {"requests": 2, "decode_s": 1.23456, "gpu_wh": 0.000049}}}}',
        '{"version": 1, "days": {"2025-02-29": {}}}', '{"version": 1, "days": {"2024-02-29": {"m": {}}}}',
        '{"version": 1, "days": {"20240229": {}}}', '{"version": 1, "days": {"2024-13-01": {}}}',
        '{"version": 1, "days": {"2024-01-01": {"": {}}}}', '{"version": 1, "days": {"2024-01-01": {"m": []}}}',
        '{"version": 1, "days": {"2024-01-01": {"m": {"requests": 1.5}}}}',
        '{"version": 1, "days": {"2024-01-01": {"m": {"requests": 2.0, "x": "junk"}}}}',
        '{"version": 1, "days": {"2024-01-01": {"m": {"served_s": -1}}}}',
        '{"version": 1, "days": {"2024-01-01": {"m": {"served_s": true}}}}',
        '{"version": 1, "days": {"2024-01-01": {"m": {"served_s": NaN}}}}',
        '{"version": 1, "days": [], "recent": []}', '{"version": 1, "recent": {}}',
        '{"version": 1, "recent": [["a", 1], ["b", null], ["c", 2.5]]}', '{"version": 1, "recent": [["", 1]]}',
        '{"version": 1, "recent": [["a"]]}', '{"version": 1, "recent": [["a", "1"]]}',
        '{"version": 1, "days": {"2024-01-01": {"z": {"requests": 1}, "a": {"requests": 3, "served_s": 0.0005}},'
        ' "2023-06-30": {"\\u00e9\\n\\"q": {"prompt_tokens": 12345678901}}}, "recent": [["k\\u2028", 1e20]]}',
    ]
    parse = []
    for text in docs:
        try:
            d, r = uh.parse_doc(json.loads(text))
            parse.append([text, json.dumps(uh.build_doc(d, r), ensure_ascii=False, separators=(",", ":"))])
        except uh.BadFile:
            parse.append([text, None])

    # a recorded sequence
    tmp = tempfile.mkdtemp(prefix="agentstart-golden-usage-")
    path = os.path.join(tmp, "usage.json")
    h = uh.UsageHistory(path, clock=lambda: T0, max_seen=40, recent_persist=25)
    steps = []
    models = ["Qwen3-8B", " Qwen3-8B ", "", None, "gemma"]
    keys = [f"r{i}" for i in range(30)]
    for _ in range(300):
        kind = rnd.random()
        now = day(T0 - rnd.choice([0, 3600 * 5, 86400, 86400 * 3, 86400 * 399, 86400 * 401]) - rnd.random() * 1000)
        if kind < 0.6:
            reqs = []
            for _ in range(rnd.randrange(0, 5)):
                t = rnd.choice([None, day(now - rnd.random() * 100), day(T0 - 86400 * 500), float("nan")])
                reqs.append(dict(key=rnd.choice(keys + [""]), time=t,
                                 decode_tps=rnd.choice([None, 0.0, -1.0, 12.5, rnd.random() * 80]),
                                 prompt_tokens=rnd.choice([None, 0, -3, rnd.randrange(1, 9000)]),
                                 generated_tokens=rnd.choice([None, 0, rnd.randrange(1, 3000)])))
            model = rnd.choice(models)
            metered = rnd.random() < 0.5
            sample = MetricsSample(model=model, requests=tuple(RequestSample(**r) for r in reqs))
            n = h.record(sample, now=now, metered=metered)
            steps.append(["record", model, [{**r, "time": None if r["time"] is None or r["time"] != r["time"]
                                               else r["time"], "nan": r["time"] is not None and r["time"] != r["time"]}
                                              for r in reqs], now, metered, n])
        elif kind < 0.75:
            s = rnd.choice([0.0, -1.0, 5.0, 61.5, rnd.random() * 100])
            model = rnd.choice(models)
            h.add_served(model, s, now=now)
            steps.append(["served", model, s, now])
        elif kind < 0.9:
            wh, busy = rnd.choice([0.0, -1.0, 0.01, rnd.random()]), rnd.choice([0.0, -1.0, 0.005, rnd.random() * 2])
            model = rnd.choice(models)
            h.add_energy(model, wh, busy, now=now)
            steps.append(["energy", model, wh, busy, now])
        elif kind < 0.93:
            h.begin_session()
            steps.append(["session"])
        else:
            h.flush()
            with open(path, "rb") as f:
                steps.append(["flush", f.read().decode("utf-8")])
    h._dirty = True
    h.flush()
    with open(path, "rb") as f:
        final = f.read().decode("utf-8")
    view = {
        "days": [[d.date.isoformat(), d.total.requests, d.total.decode_tps, [[m.model, m.requests] for m in d.models]]
                 for d in h.days(limit=5)],
        "totals": [[n, s.total.requests, s.total.generated_tokens, s.total.decode_tps, s.total.tokens_per_wh,
                    s.active_days, None if s.first is None else s.first.isoformat(),
                    [[m.model, m.requests, m.served_s] for m in s.models]]
                   for n in (1, 7, 30, None) for s in [h.totals(n)]],
    }
    # energy meter
    em = uh.EnergyMeter()
    meter = []
    for _ in range(200):
        j = rnd.choice([None, rnd.random() * 1e6, 5e5, float("inf")])
        now = rnd.choice([rnd.random() * 100, 10.0, 12.0, 20.0])
        serving, busy = rnd.random() < 0.8, rnd.random() < 0.4
        added = em.step(j, now, serving, busy)
        took = list(em.take()) if rnd.random() < 0.2 else None
        meter.append([None if j is None or j == float("inf") else j, j == float("inf"), now, serving, busy, added,
                      em.metering, took])
    import datetime as dt
    import history_dialog as hd
    nums = [0, -1, 0.4, 1, 999, 1902, 9999.4, 9999.5, 10000, 99949, 99950, 186000, 999499, 999500, 999999, 3.42e6,
            1.37e9, 9.995e11, 2.5e12, float("nan")] + [rnd.random() * 10 ** rnd.randrange(0, 12) for _ in range(200)]
    fnum = [x for x in nums if x == x]
    today = dt.date.fromisoformat(uh.day_key(T0))
    fmt = {
        "count": [[x, hd.fmt_count(x)] for x in fnum],
        "tps": [[x, hd.fmt_tps(x)] for x in fnum] + [[None, hd.fmt_tps(None)]],
        "served": [[x, hd.fmt_served(x)] for x in fnum + [29.9, 30.0, 89.9, 3599, 3600, 222000]],
        "wh": [[x, hd.fmt_wh(x)] for x in fnum + [0.0049, 0.005, 9.994, 9.995, 99.94, 99.95, 1234.5]],
        "tpw": [[x, hd.fmt_tok_per_wh(x)] for x in fnum] + [[None, hd.fmt_tok_per_wh(None)]],
        "day": [[(d := today - dt.timedelta(days=k)).isoformat(), hd.fmt_day(d, today), hd.fmt_date(d)]
                for k in [*range(0, 800, 7), 1]],
    }
    views = []
    for rng in (7, 30, None, 1):
        v = hd.build_view(h, rng, today)
        views.append({"range": rng, "total_label": v.total_label, "total": list(v.total), "bars": list(v.bars),
                      "rows": [[r.kind == "day", r.label, list(r.cells)] for r in v.rows], "note": v.table_note,
                      "axis": list(v.axis)})
    return {"fmt": fmt, "views": views, "today": uh.day_key(T0), "days_of": days_of, "parse": parse,
            "steps": steps, "final": final,
            "view": view, "meter": meter}
