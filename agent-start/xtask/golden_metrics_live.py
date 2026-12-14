"""Golden data for MetricsStore, StrataPoller and the status line's activity texts (crates/core/src/metrics_store.rs):
seeded random sequences of Strata /metrics documents fed to the Python store and poller (fake fetchers, no HTTP)."""
from __future__ import annotations

import random

NAME = "metrics_live"


def _req(rnd, i):
    r = {"id": f"r{i:04d}", "time": 1000.0 + i + rnd.choice([0, 0.5]), "duration_s": 2.0, "finish": "stop",
         "prompt_tokens": rnd.choice([10, 300, 2000, 90000]), "reused": rnd.choice([0, 0, 100]),
         "output_tokens": rnd.choice([1, 20, 200, 4000]), "prompt_total": 2000,
         "prompt_read": rnd.choice([0, 300, 2000]),
         "prompt_ms": rnd.choice([0, 30.0, 500.0]), "decode_ms": rnd.choice([0, 2000.0]),
         "decode_tok_s": rnd.choice([None, 0, 55.5, 101.25])}
    if rnd.random() < 0.1:
        r["time"] = None
    return r


def _live(rnd, step):
    state = rnd.choice(["idle", "reading", "generating", None, "odd"])
    lv = {"state": state, "queued": rnd.choice([0, 0, 1, 3])}
    if state == "reading":
        total = rnd.choice([None, 0, 50000, 120000])
        lv.update({"prompt_read": min(step * rnd.choice([0, 1000, 7000]), 120000) if rnd.random() < 0.9 else None,
                   "prompt_total": total, "prompt_tokens": rnd.choice([None, 120000]),
                   "prefill_tok_s_mean": rnd.choice([None, 0, 1500.0, 2200.5])})
    if state == "generating":
        lv.update({"generated": rnd.choice([None, 0, 12, 1234]), "decode_tok_s": rnd.choice([None, 0, 88.8]),
                   "decode_tok_s_mean": rnd.choice([None, 77.7]), "max_tokens": 4096,
                   "phase": rnd.choice([None, "thinking", "answering", "writing a tool call: grep"])})
    if rnd.random() < 0.1:
        lv["parallel"] = True
    return lv


def generate():
    import main_view
    import metrics_store as ms

    rnd = random.Random(20261216)
    runs = []
    for _run in range(40):
        store = ms.MetricsStore()
        statuses = []

        def fstatus(_root, statuses=statuses):
            st = rnd.choice([None, {"busy": True}, {"phase": "tool call complete", "tool": "grep"},
                             {"phase": "answering"}, {"phase": "writing a tool call: ls"}])
            statuses.append(st)
            return st

        docs = []
        poller = ms.StrataPoller(fetch_metrics=lambda _r, all_requests=False, d=docs: d[-1], fetch_status=fstatus)
        model = rnd.choice(["m1", "m2"])
        steps = []
        nreq = 0
        for step in range(rnd.randint(3, 25)):
            if rnd.random() < 0.08:
                model = "m3"
            nreq += rnd.choice([0, 0, 1, 2])
            reqs = [_req(rnd, i) for i in range(max(0, nreq - 12), nreq)][::-1]
            doc = {"engine": {"model": model, "max_context": rnd.choice([None, 262144, 1048576])},
                   "live": _live(rnd, step), "requests": reqs, "totals": {"requests": nreq},
                   "time": 5000.0 + step * rnd.choice([0.1, 1.0, 1.0]),
                   "hardware": {"gpu_mem_used": 8e9, "gpu_mem_total": rnd.choice([0, 24e9])}}
            if rnd.random() < 0.05:
                doc = "junk"
            docs.append(doc)
            before = len(statuses)
            sample = poller.poll("http://127.0.0.1:1", catch_up=step == 0)
            used_status = statuses[before] if len(statuses) > before else "none"
            added = store.ingest(sample)
            act = store.activity()
            texts = main_view.AppView._activity_texts(act, "Model") if act else None
            steps.append({
                "doc": doc, "catch_up": step == 0, "status": used_status,
                "last_end": None if sample is None or sample.last_end is None
                else [sample.last_end.tool_call, sample.last_end.tool],
                "added": added, "decode": store.decode_series(), "prompt": store.prompt_series(),
                "live_decode": store.live_decode, "live_prompt": store.live_prompt,
                "context": list(store.context_readout()) if store.context_readout() else None,
                "activity": None if act is None else [act["kind"], act["queued"], act["frac"], act["rate"]],
                "texts": None if texts is None else list(texts), "model": store.model, "len": len(store)})
        runs.append(steps)
    nums = [0, 0.4, 0.5, 1.5, 2.5, 999.5, 1000, 1234567.5, -0.4, -1234.6, 1e15]
    return {"runs": runs, "thousands": [[x, f"{x:,.0f}"] for x in nums]}
