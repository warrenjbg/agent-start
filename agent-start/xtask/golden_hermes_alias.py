"""Golden data for crates/core/src/hermes_alias.rs: the validators, the JSON entry, find_hermes over fixed
environments and parse_get_output / _parse_full over hand-written and seeded random YAML-ish text. Pure functions
only: hermes is never run (no run seam is called), the existence check is a fixed set."""
from __future__ import annotations

import random

NAME = "hermes_alias"

MODELS = ["", " ", "m", "Qwen3.8-27B-UD-IQ4_XS", "--profile=x", "123", "true", "null", "[a]", "{b}", "it's",
          r"C:\m\x.gguf", "a b", "\u00e9moji \U0001F600", " a", "a ", "a\tb", "a\x00b", "a\x7f", "a\x85", "a\u2028",
          "a\u2029", "a\ufeff", "a\ufffe", "a\uffff", "x" * 200, "x" * 201, "\u00e9" * 201, "a&calc", 'a"b', "a|b",
          "50%", "a^b", "<a>", "hi!", "a&b|c<d", "\u3000a", "a\u3000", "\u3000", "a\u00a0", "\u2003"]
URLS = ["http://127.0.0.1:9931/v1", "http://127.0.0.1:1/v1", "http://127.0.0.1:65535/v1", "http://127.0.0.1:65536/v1",
        "http://127.0.0.1:0/v1", "http://127.0.0.1:09931/v1", "http://127.0.0.1:99999/v1", "http://127.0.0.1:123456/v1",
        "http://localhost:9931/v1", "http://127.0.0.1:9931/v1/", "https://127.0.0.1:9931/v1", "",
        "http://127.0.0.1:\uff19\uff19/v1", "http://127.0.0.1:/v1", " http://127.0.0.1:9931/v1"]
EXISTS = {r"C:\Users\me\AppData\Local\hermes\bin\hermes.exe", r"C:\Tools\hermes.exe",
          r"C:\Program Files\Hermes\bin\hermes.exe", r"\\nas\share\hermes.exe", r"C:\T\HERMES.EXE"}
ENVS = [{}, {"LOCALAPPDATA": r"C:\Users\me\AppData\Local"}, {"PATH": r"C:\Windows;C:\Tools"},
        {"LocalAppData": r"C:\Users\me\AppData\Local", "Path": r"C:\Tools"},
        {"PATH": r'"C:\Program Files\Hermes\bin";C:\Windows'}, {"PATH": r'C:\Pro"gram\bin;C:\Tools'},
        {"PATH": r"bin;.\tools;..\x;C:tools;\rooted"}, {"LOCALAPPDATA": r"AppData\Local", "PATH": ""},
        {"PATH": ' ; ;"";C:\\Tools'}, {"PATH": r"\\nas\share"}, {"PATH": r"C:\T"}, {"PATH": "C:\\Tools\\"},
        {"LOCALAPPDATA": '"C:\\Users\\me\\AppData\\Local"'}, {"PATH": "C:\\Tools\x00"},
        {"path": r"C:\Tools", "PATH": r"C:\Windows"}]
EXES = ["", "hermes.exe", r"C:\Tools\hermes.exe", r"C:\Tools\hermes.cmd", r"\Tools\hermes.exe", r"C:hermes.exe",
        r"\\nas\share\hermes.exe", r"C:\T\HERMES.EXE", r"C:\gone\hermes.exe", "C:\\Tools\\hermes.exe\x00",
        r"C:\Tools\hermes.exe.bak", r"C:\Tools\my-hermes.exe"]

HAND = [
    "model: Qwen3.8-27B-UD-IQ4_XS\r\nprovider: custom\r\nbase_url: http://127.0.0.1:9931/v1\r\n",
    "\ufeffmodel: m\nprovider: custom", "model: 'it''s'\nprovider: custom", "model: ''", 'model: ""',
    'model: "a\\x41\\u00e9\\U0001F600\\t\\"\\\\\\/\\ b"', 'model: "\\N\\_\\L\\P\\e\\0\\a\\b\\v\\f\\r\\n"',
    'model: "bad \\q"', 'model: "\\x4"', 'model: "\\U00110000"', 'model: "a\\\n   b"',
    "model: a\n  b\n\n  c\nprovider: custom", "model: a # c\nx: y", "model: a#b", "model:\n- a\n- b\nprovider: custom",
    "model:\n  nested: x", "model: [1, 2]", "model: {a: 1}", "model: &x a", "model: *x", "model: !tag a",
    "model: |\n  a", "model: >\n  a", "model: - a", "model: -a", "model: ? a", "model: :a", "model: a: b",
    "model: a:", "model: a:b", "model: 'unterminated\nprovider: custom", 'model: "unterminated',
    "model: 'a' x", "model: 'a' # c", 'model: "a"   ', "model: 'a\n\n  b'", 'model: "a  \n  b"', 'model: "a\\t \n b"',
    "model: x\nmodel: y", "  indented: x", "# comment\nmodel: x", "model x", "model:x", "1model: x", '"model": x',
    "'model': x", '"model\': x', "mo-del_1: x", "model:\t x", "model: \t", "", "   \n  ", "\r\n", "{}", "[]",
    '{"model": "m", "provider": "custom"}', '{"model": 123, "provider": "custom"}', '{"model": "m"', '{"a": NaN}',
    '{"model": "a", "model": 5}', '{"model": 5, "model": "a"}', ' {"model": "m"} ', '{"model": "m"} x',
    "model: m\r\rprovider: custom", "- a\n- b", "model: a\n- b", "model:\n\n- b", "model: \u00e9\u00e8",
]
SCALARS = ["123", "-1", "+0", "0", "00", "07", "08", "0o7", "0b101", "0b2", "0x1F", "0xg", "1_000", "1:30", "1:60",
           "190:20:30", "1.5", "1.", ".5", "1e5", "1.0e+5", "1.0e5", ".inf", "-.Inf", ".NaN", ".nan.", "1:30.5",
           "true", "True", "TRUE", "tRue", "yes", "Y", "on", "OFF", "no", "null", "Null", "~", "NULL", "nil",
           "2024-01-02", "2024-1-2", "2024-01-02T03:04:05", "2024-1-2 3:04:05.5 Z", "2024-01-02t03:04:05+01:00",
           "2024-01-02 03:04:05 -5", "2024-01-02x", "=", "==", "<<", "<", "Qwen", "a b", "1 2", "-", "--", ".", "..",
           "1.2.3", "+", "+.inf", "0x", "_1", "1__", "12:", ":12", "1:2:3", "-0b1", "+0x1_f"]


def _rand_text(rnd: random.Random) -> str:
    parts = ["model", "provider", "base_url", "x", '"q"', "'s'", "-", "#", ":", ": ", "\t", " ", "  ", "\n", "\r\n",
             "'", '"', "\\", "\\n", "\\x41", "\\u00e9", "a", "b c", "123", "true", "null", "~", "[", "{", "}", "&", "*",
             "!", "|", ">", "%", "@", "`", "?", "1:30", "2024-01-02", ".5", "\u00e9", "\U0001F600", " #c", "''", '""']
    return "".join(rnd.choice(parts) for _ in range(rnd.randrange(1, 14)))


def generate():
    import hermes_alias as ha

    def parse(t):
        full = ha._parse_full(t)
        return None if full is None else {"strs": full[0], "keys": sorted(full[1])}
    rnd = random.Random(20261215)
    texts = list(HAND) + [f"model: {s}\nprovider: custom" for s in SCALARS]
    texts += [_rand_text(rnd) for _ in range(3000)]
    texts += [f"model: {_rand_text(rnd)}\nprovider: {_rand_text(rnd)}" for _ in range(2000)]
    keys = ["model", "x", '"k"']
    texts += [rnd.choice(keys) + ": " + _rand_text(rnd) + "\n  " + _rand_text(rnd) + "\n" for _ in range(1000)]
    exists = EXISTS.__contains__
    return {
        "models": [[m, ha.validate_model(m)] for m in MODELS],
        "urls": [[u, ha.validate_base_url(u)] for u in URLS],
        "entries": [[m, ha.entry_json(m, "http://127.0.0.1:9931/v1")] for m in MODELS
                    if ha.validate_model(m) is None],
        "find": [[list(e.items()), ha.find_hermes(e, exists)] for e in ENVS],
        "exe": [[x, ha._exe_problem(x, exists)] for x in EXES],
        "first_line": [[t, ha._first_line(t)] for t in
                       ["", "\n\n  x  \n", "\x1b[31merror:\x1b[0m bad\x07 thing\r\nmore", "a\x85b",
                        "\x1b[?25l\x1b[1;2Hx",
                        "\x1b[", "E" * 300, "\u2028\u2029 y", "\x0bv\x0cw", "\x1b[12;34m"]],
        "parse": [[t, parse(t)] for t in texts],
    }
