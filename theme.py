"""Design tokens for Agent Start: a calm Windows 11 utility on a neutral dark surface scale, one green accent.

Surfaces step up in lightness, never in hue: BG (the window) < SURFACE (cards) < RAISED (controls, tonal buttons,
tracks) < RAISED_HOVER; HAIRLINE is the one 1 px border/separator colour. Text has three readable steps (TEXT,
TEXT_2, TEXT_MUTED, all >= 4.5:1 on BG, SURFACE and RAISED) and TEXT_3 for marks that are not read (idle dot,
placeholders, disabled text).

The accent is the engine's green: the primary button ("Turn on", Save, Download), the serving status, live values
and the engine's share of the memory bar. Status colours are semantic: green serving, amber busy / warning, red
error, grey idle, blue reading a prompt. Destructive buttons are red and only appear on destructive actions.

Spacing is one scale (SP_1..SP_6 = 4 / 8 / 12 / 16 / 24 px), radii are one scale (R_SMALL 6 for chips and icon
buttons, R_CONTROL 8 for buttons and inputs, R_CARD 12 for cards; a big button uses R_BUTTON_L 10), and type is one
scale (FS_*) on Segoe UI Variable with Segoe UI as the fallback. Every value here is logical px: CustomTkinter
scales them, graphs.py multiplies its canvas sizes by the widget scaling itself.

There is no light theme: the app forces CustomTkinter's dark mode (main.py), so one set of tokens is enough.
"""
from __future__ import annotations

import ctypes
import logging
import tkinter.font as tkfont
from typing import Any

# --- neutral surface scale (no hue) -----------------------------------------------------------------------------------
BG = "#131417"           # window / base
SURFACE = "#1B1C20"      # cards, lists, graph canvases
RAISED = "#26272C"       # elevated: tonal buttons, inputs, gauge tracks, hover rows
RAISED_HOVER = "#303137"  # hover of RAISED controls
HAIRLINE = "#2B2C32"     # the one 1 px border / separator colour

# --- text (contrast on BG / SURFACE / RAISED) ---------------------------------------------------------------------------
TEXT = "#ECEDEF"         # primary text                        15.7 / 14.5 / 12.7 : 1
TEXT_2 = "#A8ABB2"       # secondary text                       8.0 /  7.4 /  6.5 : 1
TEXT_MUTED = "#8B8F97"   # tertiary text that is read: captions, units, notes, dashes in tables
                         #                                       5.7 /  5.2 /  4.6 : 1
TEXT_3 = "#666A72"       # marks that are not read: idle dot, placeholders, disabled text (3.4:1 on BG)

# --- the one accent (the engine's green) ---------------------------------------------------------------------------------
ACCENT = "#3DCB83"       # primary button fill, serving status, live values, the engine's memory segment
ACCENT_HOVER = "#5AD597"
ON_ACCENT = "#07140D"    # text on the accent (9.0:1)

# Older names, still read by code that predates the accent primary: they now point at the accent.
PRIMARY_HOVER = ACCENT_HOVER
ON_PRIMARY = ON_ACCENT

# --- semantic status colours ---------------------------------------------------------------------------------------------
AMBER = "#E9AB3F"        # busy (starting / stopping / loading) and warnings
BLUE = "#5AB8F0"         # the model is reading a prompt (dot + activity bar), as Strata's Monitor
RED = "#E5484D"          # error dot, error marks
RED_TEXT = "#F4A9AB"     # error copy on dark (9.7:1 on BG)
DANGER = "#C4393F"       # destructive button fill (white text 5.3:1)
DANGER_HOVER = "#AD3238"
ON_DANGER = "#FFFFFF"

LED = {"IDLE": TEXT_3, "STARTING": AMBER, "STOPPING": AMBER, "LOADING": AMBER, "ACTIVE": ACCENT, "ERROR": RED}

# --- data colours ------------------------------------------------------------------------------------------------------
MEM_APPS = "#6E7480"     # the memory bar's "other apps": one calm slate tone, clearly apart from free (RAISED)
APPS_SEG = "#4B4D55"     # neutral data grey: finished-request bars, "everything else" in the memory bar
# Muted categorical ramp for the memory bar's per-app slices, assigned by rank (biggest first). Mid lightness so no
# slice outshines the engine's green; no green in it, so the engine stays the only green; ordered so neighbouring
# slices differ in hue by >= 90 degrees (blue, ochre, violet, teal, rose, khaki, orchid, terracotta).
SEGMENT_COLORS = ("#6E8FC4", "#C0925A", "#9A7BC0", "#4FA3A0", "#C27480", "#A6A25E", "#B57AAE", "#C98A6A")

# --- spacing, radii, type --------------------------------------------------------------------------------------------
SP_1, SP_2, SP_3, SP_4, SP_6 = 4, 8, 12, 16, 24
R_SMALL = 6              # chips, icon buttons, checkboxes
R_CONTROL = 8            # buttons, inputs, menus
R_BUTTON_L = 10          # the main window's big primary button
R_CARD = 12              # cards (nested: card 12 > control 8)

FS_CAPTION = 11          # captions, units, legends, table notes
FS_BODY = 12             # body text, secondary buttons
FS_LABEL = 13            # labels that lead a row, primary buttons in dialogs
FS_TITLE = 15            # dialog titles, numbers that lead a card
FS_HEADLINE = 16         # the main window's primary button

GEAR_GLYPH = ""    # Segoe Fluent Icons "Settings"
CHEVRON_DOWN = ""  # section collapsed
CHEVRON_UP = ""    # section expanded

_FAMILY_CACHE: dict[str, str] = {}


def _pick(*candidates: str) -> str:
    """First installed family (Tk needs a root to exist); falls back to the last candidate."""
    key = "|".join(candidates)
    if key in _FAMILY_CACHE:
        return _FAMILY_CACHE[key]
    try:
        have = set(tkfont.families())
    except Exception:  # noqa: BLE001 - no root yet
        return candidates[-1]
    choice = next((c for c in candidates if c in have), candidates[-1])
    _FAMILY_CACHE[key] = choice
    return choice


def ui_family() -> str:
    return _pick("Segoe UI Variable Text", "Segoe UI")


def display_family() -> str:
    """The optical size for numbers and titles of 15 px and up."""
    return _pick("Segoe UI Variable Display", "Segoe UI Variable Text", "Segoe UI")


def semibold() -> tuple[str, str]:
    """(family, weight) for the 600 weight: Windows' own Semibold family when it is installed (Tk only knows
    normal and bold, so the weight comes from the family), else the UI family in bold."""
    family = _pick("Segoe UI Variable Text Semibold", "Segoe UI Semibold", "")
    return (family, "normal") if family else (ui_family(), "bold")


def display_semibold() -> tuple[str, str]:
    """(family, weight) for semibold numbers and titles of 15 px and up."""
    family = _pick("Segoe UI Variable Display Semibold", "Segoe UI Variable Text Semibold", "Segoe UI Semibold", "")
    return (family, "normal") if family else (ui_family(), "bold")


def mono_family() -> str:
    return _pick("Cascadia Mono", "Consolas")


def icon_family() -> str:
    return _pick("Segoe Fluent Icons", "Segoe MDL2 Assets")


def font(size: int = FS_BODY, weight: str = "normal", display: bool = False) -> Any:
    """A CTkFont on the type scale. weight "semibold" uses the Semibold family (see semibold()); display=True picks
    the Display optical size (titles, big numbers)."""
    import customtkinter as ctk
    if weight == "semibold":
        family, w = display_semibold() if display else semibold()
        return ctk.CTkFont(family=family, size=size, weight=w)
    return ctk.CTkFont(family=display_family() if display else ui_family(), size=size, weight=weight)


def mix(fg: str, bg: str, alpha: float) -> str:
    """`fg` at `alpha` opacity over `bg` as a solid #RRGGBB.

    tk.Canvas and CTk have no alpha, so tints (status badges, graph fills) are pre-blended from existing tokens.
    """
    a = min(1.0, max(0.0, float(alpha)))
    f = [int(fg[i:i + 2], 16) for i in (1, 3, 5)]
    b = [int(bg[i:i + 2], 16) for i in (1, 3, 5)]
    return "#" + "".join(f"{round(fc * a + bc * (1 - a)):02X}" for fc, bc in zip(f, b))


def tint(color: str, alpha: float = 0.16, bg: str = BG) -> str:
    """A status colour as a quiet background (status badge, hover of a coloured row)."""
    return mix(color, bg, alpha)


# --- component styles: keyword arguments for CustomTkinter widgets ---------------------------------------------------------
# Button hierarchy, the same in every window: one primary (filled accent) per view, secondary actions tonal
# (RAISED), quiet actions ghost (no fill), destructive actions red (only for an action that removes or closes
# something). Use as ctk.CTkButton(parent, text=..., **T.button("primary"), ...).
_BUTTONS: dict[str, dict[str, Any]] = {
    "primary": {"fg_color": ACCENT, "hover_color": ACCENT_HOVER, "text_color": ON_ACCENT,
                "text_color_disabled": mix(ON_ACCENT, ACCENT, 0.55)},
    "secondary": {"fg_color": RAISED, "hover_color": RAISED_HOVER, "text_color": TEXT,
                  "text_color_disabled": TEXT_3},
    "ghost": {"fg_color": "transparent", "hover_color": RAISED, "text_color": TEXT_2, "text_color_disabled": TEXT_3},
    "danger": {"fg_color": DANGER, "hover_color": DANGER_HOVER, "text_color": ON_DANGER,
               "text_color_disabled": mix(ON_DANGER, DANGER, 0.55)},
}


def button(kind: str = "secondary", radius: int = R_CONTROL) -> dict[str, Any]:
    """CTkButton colours + corner radius for one rung of the button hierarchy (primary / secondary / ghost / danger)."""
    return {**_BUTTONS[kind], "corner_radius": radius, "border_width": 0}


CHECKBOX: dict[str, Any] = {"fg_color": ACCENT, "hover_color": ACCENT_HOVER, "checkmark_color": ON_ACCENT,
                            "border_color": TEXT_3, "corner_radius": 4, "border_width": 2}
SWITCH: dict[str, Any] = {"progress_color": ACCENT, "fg_color": RAISED_HOVER, "button_color": TEXT,
                          "button_hover_color": "#FFFFFF"}
ENTRY: dict[str, Any] = {"fg_color": RAISED, "border_color": HAIRLINE, "border_width": 1, "text_color": TEXT,
                         "placeholder_text_color": TEXT_3, "corner_radius": R_CONTROL}


def dark_caption(win) -> None:
    """Windows 11: paint a window's title bar in the window colour (seamless panel). No-op elsewhere."""
    try:
        hwnd = ctypes.windll.user32.GetParent(win.winfo_id())
        dark = ctypes.c_int(1)
        ctypes.windll.dwmapi.DwmSetWindowAttribute(hwnd, 20, ctypes.byref(dark), 4)   # immersive dark mode
        color = ctypes.c_int(int(BG[5:7] + BG[3:5] + BG[1:3], 16))                  # COLORREF 0x00BBGGRR
        ctypes.windll.dwmapi.DwmSetWindowAttribute(hwnd, 35, ctypes.byref(color), 4)  # DWMWA_CAPTION_COLOR
    except Exception:  # noqa: BLE001
        logging.getLogger("agent_start").debug("caption colour not applied", exc_info=True)
