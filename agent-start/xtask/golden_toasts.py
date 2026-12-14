"""Golden data for crates/core/src/toasts.rs: toasts.build_xml on hostile text. Nothing is shown or started;
os.path.isfile is answered from a fixed name."""
from __future__ import annotations

import itertools
import os

NAME = "toasts"
ICON = r"C:\icons\app.png"
TEXTS = ["", "Strata stopped", "$(7*6) PROBE $env:USERNAME", "Cash$Grab `whoami` \"@ quotes \"",
         "<b>bold</b> & ]]> <![CDATA[ x ]]>", "'; Remove-Item C:\\nope; '", "@\"\n$(1+1)\n\"@",
         "ELDEN RING™ — ünïcødé 日本語", "a\x00b\x1bc\x7f\x85d", "nb\xa0sp\u2028ls\u200bzw\u00adsh\ufeffbom\ue000pua",
         "x" * 400, "y" * 119 + "zz", "tab\tcr\rlf\n",
         "quote ' and \" both", "emoji 😀 \U0001F3F3\uFE0F\u200D\U0001F308"]
URLS = ["", "agentstart://game-off", "agentstart://game-off\x00\x1b\n&x=1", "agentstart://" + "a" * 1020,
        "agentstart://" + "a" * 1012, "\x00\x01", " agentstart://sp ", "a'b\"c", "a'b"]


def generate():
    import toasts
    real = os.path.isfile
    try:
        os.path.isfile = lambda p: p == ICON
        cases = []
        for i, (title, msg) in enumerate(itertools.product(TEXTS, TEXTS[:6] + TEXTS[8:12])):
            u1, u2 = URLS[i % len(URLS)], URLS[(i * 7 + 3) % len(URLS)]
            launch = URLS[(i * 5 + 1) % len(URLS)]
            icon = [ICON, "", ICON + "\x00", ICON + "x", "\x00" + ICON + " ", ICON + "x" * 2000][i % 6]
            buttons = [[TEXTS[(i + 2) % len(TEXTS)][:60], u1], ["Ok", u2]][: i % 3]
            cases.append({"title": title, "msg": msg, "icon": icon, "launch": launch, "buttons": buttons,
                          "icon_file": ICON, "clean_title": toasts._clean(title, 120),
                          "xml": toasts.build_xml(title, msg, icon, [tuple(b) for b in buttons], launch)})
    finally:
        os.path.isfile = real
    return {"cases": cases}
