"""Golden data for the llama.cpp poller (crates/core/src/engines/llama_poller.rs): seeded random llama-server logs
fed in random chunks to engines.llama_cpp.LogRequests, and random /slots documents to live_from_slots. No file, no
HTTP: the chunks go to LogRequests.feed exactly as read() would hand them over."""
from __future__ import annotations

import json
import random

NAME = "llama_poller"


def _slt(func, slot, task, msg):
    return ("slot %12.*s: id %2d | task %d | " % (12, func, slot, task)) + msg


def _num(rnd, ms, n):
    if n == 0 or rnd.random() < 0.05:
        return rnd.choice(["nan", "-nan(ind)", "inf", "     nan"])
    return "%8.2f" % (1000.0 * n / ms)


def _line(rnd):
    slot, task = rnd.randint(0, 3), rnd.choice([rnd.randint(0, 12), -1])
    ms = rnd.choice([0.0, 20.5, 49.9, 50.0, 812.33, 4210.1])
    n = rnd.choice([0, 9, 15, 16, 255, 256, 1532])
    kind = rnd.random()
    if kind < 0.35:
        text = _slt("print_timings", slot, task, "prompt eval time = %10.2f ms / %5d tokens (%8.2f ms per token, %s "
                    "tokens per second)" % (ms, n, ms / n if n else 0.0, _num(rnd, ms or 1.0, n)))
    elif kind < 0.7:
        text = _slt("print_timings", slot, task, "       eval time = %10.2f ms / %5d tokens (%8.2f ms per token, %s "
                    "tokens per second)" % (ms, n, ms / n if n else 0.0, _num(rnd, ms or 1.0, n)))
    elif kind < 0.78:
        text = _slt("print_timings", slot, task, "      total time = %10.2f ms / %5d tokens" % (ms, n))
    elif kind < 0.84:
        text = "srv  log_server_r: request: POST /v1/chat/completions 127.0.0.1 200"
    elif kind < 0.88:
        text = _slt("print_timings", slot, task, "eval time = 1 ms / 20 tokens (1 ms per token, 5 tokens per second)"
                    ) + " " + _slt("print_timings", slot + 1, task, "eval time = 2 ms / 30 tokens (1 ms per token, "
                                                                     "7 tokens per second)")
    else:
        text = "slot x: id 1 | task 2 | eval time = 1 ms / 2 tokens (3 ms per token, 4 tokens per second)"
    pre = rnd.random()
    if pre < 0.1:
        text = "0.01.234.567 I " + text
    elif pre < 0.2:
        text = "\x1b[32mI \x1b[0m" + text
    elif pre < 0.28:
        text = json.dumps({"type": "log", "level": "info", "msg": text + "\n"})
    raw = text.encode("utf-8")
    if rnd.random() < 0.05:
        raw = b"\xff\xfe" + raw + b"\x80"
    return raw + rnd.choice([b"\n", b"\n", b"\r\n"])


def _slots(rnd):
    pick = rnd.random()
    if pick < 0.05:
        return rnd.choice([None, [1, 2], {"a": 1}, "x"])
    out = []
    for i in range(rnd.randint(0, 4)):
        s = {"id": i, "is_processing": rnd.choice([True, False, 1, None])}
        if rnd.random() < 0.8:
            s["next_token"] = rnd.choice([[{"n_decoded": rnd.choice([0, 0, 5, 12.5, True, None, "3"])}], [], [1],
                                          {"n_decoded": 3}])
        if rnd.random() < 0.7:
            s["n_prompt_tokens_processed"] = rnd.choice([0, 900, 1e3, None, False])
        out.append(s)
    return out


def _req(r):
    return [r.key, r.decode_tps, r.prompt_tps, r.prompt_tokens, r.generated_tokens]


def _live(lv):
    if lv is None:
        return None
    return [lv.state, lv.queued, lv.generated, lv.prompt_read]


def generate():
    from engines.llama_cpp import LogRequests, live_from_slots

    rnd = random.Random(20261215)
    runs = []
    for _run in range(20):
        lr = LogRequests("C:\\AgentStart\\logs\\llama-g.log")
        buf = b"".join(_line(rnd) for _ in range(rnd.randint(5, 70)))
        steps = []
        cut = 0
        while cut < len(buf):
            cut = min(len(buf), cut + rnd.randint(1, 400))
            pos = lr._pos
            got = lr.feed(buf[pos:cut], pos)
            steps.append({"upto": cut, "got": [_req(r) for r in got], "pos": lr._pos})
        runs.append({"log": buf.hex(), "steps": steps, "done": len(lr.done)})
    slots = []
    for _ in range(300):
        doc = _slots(rnd)
        slots.append({"doc": doc, "live": _live(live_from_slots(doc))})
    return {"runs": runs, "slots": slots}
