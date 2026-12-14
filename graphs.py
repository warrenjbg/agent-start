"""Stats graphs drawn on plain tk.Canvas (no matplotlib) in the theme's palette and fonts.

`StatRow` = header (title · tag · current value) + one graph canvas. The drawings:
  LineGraph     rolling time series against a fixed maximum (VRAM used vs total, last 5 minutes); the area under
                the line is a tint that fades toward the baseline (three pre-blended bands, no stipple)
  BarGraph      one bar per finished request (last 30) plus an optional live bar in the accent colour; scaled to a
                robust peak (`robust_peak`), so one spike cannot squash the other bars - an off-scale bar is drawn
                at full height with a light cap. Bar tops are rounded by masking their corners in the card colour
  ContextGauge  the held context over the window, a zone-tinted pill track
  MemGauge      the memory bar: the engine, the other apps (a slice per big app), free memory as the track

Light gridlines (a dashed line at the scale maximum, a dotted one half-way, a solid baseline) and one label: the
scale maximum, in the left gutter, in the UI font (Segoe UI's digits are tabular).

tk.Canvas is not scaled by CustomTkinter, so every pixel size and font here is multiplied by the widget scaling at
draw time; the canvas fills a CTkFrame wrapper that CTk does scale, so 100 % and 150 % DPI lay out identically.
"""
from __future__ import annotations

import math
import tkinter as tk

import customtkinter as ctk

import theme as T
from ram_breakdown import segments
from text_util import CONTEXT_AMBER, CONTEXT_RED

ROW_H = 82            # logical px: 10 pad + 16 header + 6 gap + 40 canvas + 10 pad
CANVAS_H = 40
BAR_SLOTS = 30
GUTTER = 34           # left column for the max-scale label, so data is never drawn under it

_NICE = (1.0, 1.2, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0)


def nice_ceil(v: float) -> float:
    """Smallest 'round' scale maximum >= v (1 / 1.2 / 1.5 / 2 / 2.5 / 3 / 4 / 5 / 6 / 8 x 10^n)."""
    if not v or v <= 0 or not math.isfinite(v):
        return 1.0
    exp = math.floor(math.log10(v))
    base = 10.0 ** exp
    for m in _NICE:
        if m * base >= v * 0.999999:
            return m * base
    return 10.0 * base


OUTLIER_FACTOR = 2.0   # a value above this x the median is an outlier candidate ...
OUTLIER_SHARE = 10     # ... and at most 1 per this many values (min 1) may be excluded from the scale


def robust_peak(values) -> float:
    """The scale peak of a bar series, ignoring a few extreme outliers.

    Values above OUTLIER_FACTOR x the median are left out of the peak when they are at most max(1, n // OUTLIER_SHARE)
    of n >= 4 values (a spike, e.g. a tiny answer's inflated rate); more of them are a real spread and count. Fewer
    than 4 values: plain max. Non-positive / non-finite values are ignored; nothing left -> 0.
    """
    vals = sorted(float(v) for v in values if isinstance(v, (int, float)) and math.isfinite(v) and v > 0)
    if not vals:
        return 0.0
    n = len(vals)
    if n < 4:
        return vals[-1]
    med = vals[n // 2] if n % 2 else (vals[n // 2 - 1] + vals[n // 2]) / 2.0
    inliers = [v for v in vals if v <= OUTLIER_FACTOR * med]
    if inliers and n - len(inliers) <= max(1, n // OUTLIER_SHARE):
        return inliers[-1]
    return vals[-1]


def fmt_scale(v: float) -> str:
    """Compact axis label: 120, 1.5k, 4k."""
    if v >= 1000:
        k = v / 1000.0
        return f"{k:.0f}k" if abs(k - round(k)) < 0.05 else f"{k:.1f}k"
    if v >= 10 or abs(v - round(v)) < 0.05:
        return f"{v:.0f}"
    return f"{v:.1f}"


def fmt_rate(v: float) -> str:
    """Current-value text for a tok/s figure: one decimal below 1000, thousands separator above."""
    return f"{v:,.0f}" if v >= 1000 else f"{v:.1f}"


class _Graph(tk.Canvas):
    """Canvas that redraws itself on resize; subclasses implement _paint(w, h, s)."""

    def __init__(self, master) -> None:
        super().__init__(master, bg=T.SURFACE, highlightthickness=0, bd=0, takefocus=0)
        self._empty: str | None = "…"
        self._max_label = ""
        self.bind("<Configure>", lambda _e: self.redraw())

    def scale(self) -> float:
        try:
            return float(ctk.ScalingTracker.get_widget_scaling(self))
        except Exception:  # noqa: BLE001 - canvas not attached to a CTk window (tests)
            return 1.0

    def _font(self, family: str, px: float, s: float) -> tuple:
        return (family, -max(8, round(px * s)))          # negative size = pixels, so it tracks the scaling

    def _round_ends(self, x0: float, y0: float, x1: float, y1: float, r: float, bg: str = T.SURFACE,
                    corners: str = "tl tr bl br") -> None:
        """Round the named corners of the box drawn at (x0, y0)-(x1, y1): each corner outside a radius-r quarter
        circle is painted over in `bg` (tk.Canvas has no clip paths; this keeps every bar one rectangle)."""
        r = max(0.0, min(r, (x1 - x0) / 2.0, (y1 - y0) / 2.0))
        if r < 1.0:
            return
        steps = 5
        for name, cx, cy, sx, sy in (("tl", x0 + r, y0 + r, -1, -1), ("tr", x1 - r, y0 + r, 1, -1),
                                     ("bl", x0 + r, y1 - r, -1, 1), ("br", x1 - r, y1 - r, 1, 1)):
            if name not in corners:
                continue
            pts = [cx + sx * r, cy + sy * r]                     # the box corner itself
            for i in range(steps + 1):
                a = math.pi / 2 * i / steps
                pts += [cx + sx * r * math.cos(a), cy + sy * r * math.sin(a)]
            self.create_polygon(pts, fill=bg, outline=bg, width=1, tags=("corner",))

    def redraw(self) -> None:
        try:
            w, h = self.winfo_width(), self.winfo_height()
        except tk.TclError:
            return
        if w < 8 or h < 8:
            return
        s = self.scale()
        self.delete("all")
        if self._empty:
            self.create_text(w / 2, h / 2 - 1, text=self._empty, fill=T.TEXT_MUTED,
                             font=self._font(T.ui_family(), 11, s))
            return
        self._paint(w, h, s)

    def _paint(self, w: int, h: int, s: float) -> None:
        raise NotImplementedError

    def _frame(self, w: int, h: int, s: float) -> tuple[int, int, int]:
        """Dashed line at the scale maximum, a dotted one half-way, solid baseline, and the max-scale label in the
        left gutter (level with the dashed line it names). Returns (x_left, y_top, y_bottom) of the plot area."""
        font = self._font(T.ui_family(), 10, s)
        x0 = round(GUTTER * s)
        y_top, y_bot = round(abs(font[1]) / 2) + 1, h - 1
        self.create_line(x0, y_top, w, y_top, fill=T.HAIRLINE, dash=(2, 3))
        y_mid = round((y_top + y_bot) / 2)
        self.create_line(x0, y_mid, w, y_mid, fill=T.mix(T.HAIRLINE, T.SURFACE, 0.6), dash=(1, 3))
        self.create_line(x0, y_bot, w, y_bot, fill=T.HAIRLINE)
        if self._max_label:
            self.create_text(0, y_top, anchor="w", text=self._max_label, fill=T.TEXT_MUTED, font=font)
        return x0, y_top, y_bot


class LineGraph(_Graph):
    """Time series over a rolling window; `spans` (the time Strata was running) are drawn in the accent."""

    def __init__(self, master, window_s: float = 300.0) -> None:
        super().__init__(master)
        self.window_s = float(window_s)
        self._samples: tuple[tuple[float, float], ...] = ()
        self._max = 1.0
        self._now = 0.0
        self._spans: tuple[tuple[float, float], ...] = ()

    def set_data(self, samples, maximum: float, now: float, spans=(), max_label: str = "",
                 empty: str | None = None) -> None:
        self._samples = tuple(samples)
        self._max = float(maximum) if maximum and maximum > 0 else 1.0
        self._now = float(now)
        self._spans = tuple((float(a), float(b)) for a, b in spans)
        self._max_label = max_label
        self._empty = empty
        self.redraw()

    def _xy(self, t: float, v: float, x0: int, w: int, y_top: int, y_bot: int) -> tuple[float, float]:
        x = w - 1 - (self._now - t) / self.window_s * (w - 1 - x0)
        y = y_bot - min(1.0, max(0.0, v / self._max)) * (y_bot - y_top)
        return x, y

    @staticmethod
    def _clip(samples, t0: float, t1: float) -> list[tuple[float, float]]:
        """The part of the polyline inside [t0, t1], with interpolated end points."""
        out: list[tuple[float, float]] = []
        for i, (t, v) in enumerate(samples):
            if t < t0 or t > t1:
                continue
            if not out and i > 0 and samples[i - 1][0] < t0 < t:
                pt, pv = samples[i - 1]
                out.append((t0, pv + (v - pv) * (t0 - pt) / (t - pt)))
            out.append((t, v))
            if i + 1 < len(samples) and samples[i + 1][0] > t1 > t:
                nt, nv = samples[i + 1]
                out.append((t1, v + (nv - v) * (t1 - t) / (nt - t)))
        return out

    FADE = (1.0, 0.6, 0.3)       # the area tint per band, top to bottom, as a share of the series' fill alpha

    def _series(self, pts, x0, w, y_top, y_bot, line: str, alpha: float, width: float) -> None:
        """The line over an area tint that fades toward the baseline: the area is drawn once per band, each
        copy clipped (y clamped) to start lower and painted lighter, so three solid polygons make the gradient."""
        if len(pts) < 2:
            return
        xy = [self._xy(t, v, x0, w, y_top, y_bot) for t, v in pts]
        bands = len(self.FADE)
        for i, share in enumerate(self.FADE):
            floor = y_top + (y_bot - y_top) * i / bands
            poly = [c for x, y in xy for c in (x, max(y, floor))] + [xy[-1][0], y_bot, xy[0][0], y_bot]
            self.create_polygon(*poly, fill=T.mix(line, T.SURFACE, alpha * share), outline="", tags=("area",))
        self.create_line(*[c for p in xy for c in p], fill=line, width=width, joinstyle="round", capstyle="round",
                         smooth=False)

    def _paint(self, w: int, h: int, s: float) -> None:
        x0, y_top, y_bot = self._frame(w, h, s)
        t_min = self._now - self.window_s
        samples = [p for p in self._samples if p[0] >= t_min]
        width = max(1.0, 1.5 * s)
        self._series(samples, x0, w, y_top, y_bot, T.TEXT_3, 0.22, width)
        in_span = False
        for a, b in self._spans:
            self._series(self._clip(samples, max(a, t_min), b), x0, w, y_top, y_bot, T.ACCENT, 0.26, width)
            in_span = in_span or bool(samples and a <= samples[-1][0] <= b)
        self.create_line(x0, y_bot, w, y_bot, fill=T.HAIRLINE)
        if samples:
            x, y = self._xy(*samples[-1], x0, w, y_top, y_bot)
            r = max(2.0, 3.0 * s)
            x, y = min(x, w - r - 2), min(max(y, r + 1), h - r - 2)
            ring = max(1.0, round(1.5 * s))
            self.create_oval(x - r - ring, y - r - ring, x + r + ring, y + r + ring, fill=T.SURFACE, outline="")
            self.create_oval(x - r, y - r, x + r, y + r, fill=T.ACCENT if in_span else T.TEXT_2, outline="")


class BarGraph(_Graph):
    """One bar per finished request, newest on the right; `live` adds an accent bar for the running request."""

    def __init__(self, master, slots: int = BAR_SLOTS) -> None:
        super().__init__(master)
        self.slots = max(2, int(slots))
        self._values: list[float] = []
        self._live: float | None = None
        self.scale_max = 1.0
        self.clipped = 0                                    # bars above scale_max (drawn full height + cap)

    def set_data(self, values, live: float | None = None, empty: str | None = None) -> None:
        self._values = [float(v) for v in values][-self.slots:]
        self._live = float(live) if live is not None and live > 0 else None
        shown = self._values[-(self.slots - 1):] + [self._live] if self._live is not None else self._values
        peak = robust_peak(shown)
        self.scale_max = nice_ceil(peak)
        self.clipped = sum(1 for v in shown if v > self.scale_max)
        self._max_label = fmt_scale(self.scale_max) if peak > 0 else ""
        self._empty = empty if peak <= 0 else None
        self.redraw()

    def _paint(self, w: int, h: int, s: float) -> None:
        x0, y_top, y_bot = self._frame(w, h, s)
        slot = (w - x0) / self.slots
        bar_w = max(2.0, min(slot - max(1.0, round(2 * s)), slot * 0.72))
        bars: list[tuple[float, str]] = [(v, T.APPS_SEG) for v in self._values]
        if bars:
            bars[-1] = (bars[-1][0], T.TEXT_2)               # the latest finished request reads a step brighter
        if self._live is not None:
            bars = bars[-(self.slots - 1):] + [(self._live, T.ACCENT)]
        first = self.slots - len(bars)
        for i in range(first):                                # empty slots: quiet ticks, so the row reads as a scale
            x = x0 + i * slot + (slot - bar_w) / 2
            self.create_line(x, y_bot - round(2 * s), x + bar_w, y_bot - round(2 * s), fill=T.RAISED)
        cap = max(2.0, round(2 * s))
        radius = min(bar_w / 2.0, max(1.5, 2.0 * s))
        for i, (v, color) in enumerate(bars):
            x = x0 + (first + i) * slot + (slot - bar_w) / 2
            top = y_bot - max(2.0, min(1.0, v / self.scale_max) * (y_bot - y_top))
            self.create_rectangle(x, top, x + bar_w, y_bot, fill=color, outline="", tags=("bar",))
            if v > self.scale_max:                            # off-scale: a light cap says "taller than shown"
                self.create_rectangle(x, top, x + bar_w, top + cap, fill=T.mix(T.TEXT, color, 0.6), outline="",
                                      tags=("cap",))
            if y_bot - top >= 2 * radius + 1:                 # rounded top corners (short bars stay square)
                self._round_ends(x, top, x + bar_w, y_bot, radius, corners="tl tr")


class ContextGauge(_Graph):
    """Horizontal fill pill: how much of the engine's window the held context fills. The owner passes the zone
    colour (text_util.context_level -> a palette colour). The unfilled track is a zone map — dim green / amber /
    red segments — so the warning zones are visible ahead of the fill; the fill itself is the bright colour of
    the current zone."""

    ZONE_MIX = 0.45              # how strongly the unfilled track carries its zone colour (0 = neutral, 1 = solid)

    def __init__(self, master) -> None:
        super().__init__(master)
        self._frac: float | None = None
        self._color: str = T.ACCENT

    def set_data(self, frac: float | None, color: str | None = None, empty: str | None = None) -> None:
        self._frac = frac if frac is not None and math.isfinite(frac) and frac >= 0 else None
        if color:
            self._color = color
        self._empty = empty
        self.redraw()

    def _pill(self, x0: float, y0: float, x1: float, y1: float, fill: str, tag: str) -> None:
        r = (y1 - y0) / 2.0
        pts = [x0 + r, y0, x1 - r, y0, x1, y0, x1, y0 + r, x1, y1 - r, x1, y1,
               x1 - r, y1, x0 + r, y1, x0, y1, x0, y1 - r, x0, y0 + r, x0, y0]
        self.create_polygon(pts, smooth=True, fill=fill, outline="", tags=(tag,))

    def _paint(self, w: int, h: int, s: float) -> None:
        track_h = max(6.0, round(8 * s))
        y0 = (h - track_h) / 2.0
        x0, x1 = round(2 * s), float(w - round(2 * s))
        span = x1 - x0
        zones = ((0.0, CONTEXT_AMBER, T.mix(T.ACCENT, T.SURFACE, self.ZONE_MIX)),
                 (CONTEXT_AMBER, CONTEXT_RED, T.mix(T.AMBER, T.SURFACE, self.ZONE_MIX)),
                 (CONTEXT_RED, 1.0, T.mix(T.RED, T.SURFACE, self.ZONE_MIX)))
        for a, b, color in zones:
            self.create_rectangle(x0 + a * span, y0, x0 + b * span, y0 + track_h,
                                  fill=color, outline="", tags=("track",))
        self._pill(x0, y0, x0 + track_h, y0 + track_h, zones[0][2], "track")    # rounded ends …
        self._pill(x1 - track_h, y0, x1, y0 + track_h, zones[2][2], "track")    # … over the square joins
        frac = min(1.0, self._frac) if self._frac is not None else 0.0
        if frac > 0:                                                            # last: the fill covers what it passed
            fx = x0 + frac * span
            self._pill(x0, y0, max(x0 + track_h, fx), y0 + track_h, self._color, "fill")


class MemGauge(_Graph):
    """The memory bar: consecutive parts (colour, fraction of physical RAM) from the left, the rest of the track is
    free memory. The owner orders the parts (the engine first, then one slice per big app, then everything else);
    a 2 px gap in the card colour separates neighbours, so two muted slices never run into each other, and the
    bar's ends are rounded."""

    BAR = 10                     # logical px

    def __init__(self, master) -> None:
        super().__init__(master)
        self._empty = None                                 # the bar always has something to draw
        self._parts: tuple[tuple[str, float], ...] = ()

    def set_parts(self, parts) -> None:
        new = tuple((str(c), max(0.0, float(f))) for c, f in parts)
        if new != self._parts:
            self._parts = new
            self.redraw()

    def _paint(self, w: int, h: int, s: float) -> None:
        bar_h = min(float(h), max(6.0, round(self.BAR * s)))
        y0 = (h - bar_h) / 2.0
        y1 = y0 + bar_h
        self.create_rectangle(0, y0, w, y1, fill=T.RAISED, outline="", tags=("track",))
        gap = max(1.0, round(1 * s))                      # a hairline between the engine and the apps
        for x0, x1, color in segments(float(w), list(self._parts), gap):
            self.create_rectangle(x0, y0, x1, y1, fill=color, outline="", tags=("seg",))
        self._round_ends(0, y0, w, y1, bar_h / 2.0)


class StatRow(ctk.CTkFrame):
    """Fixed-height row: `title` left, muted `tag` + the current value (semibold) right, graph underneath.

    No horizontal padding of its own: the owner grids it with padx=12, which also keeps this (square) frame off
    the rounded corners of the card it sits in.
    """

    def __init__(self, master, title: str, graph_factory, fg_color: str = "transparent") -> None:
        super().__init__(master, fg_color=fg_color, height=ROW_H, corner_radius=0)
        self.grid_propagate(False)
        self.grid_columnconfigure(0, weight=1)
        self.title = ctk.CTkLabel(self, text=title, font=T.font(T.FS_BODY), text_color=T.TEXT_2, anchor="w",
                                  height=16)
        self.title.grid(row=0, column=0, sticky="w", pady=(10, 6))
        self.tag = ctk.CTkLabel(self, text="", font=T.font(T.FS_CAPTION), text_color=T.TEXT_MUTED, anchor="e",
                                height=16)
        self.tag.grid(row=0, column=1, sticky="e", padx=(0, 6), pady=(10, 6))
        self.value = ctk.CTkLabel(self, text="–", font=T.font(T.FS_BODY, "semibold"), text_color=T.TEXT_3,
                                  anchor="e", height=16)
        self.value.grid(row=0, column=2, sticky="e", pady=(10, 6))
        self._wrap = ctk.CTkFrame(self, fg_color=T.SURFACE, height=CANVAS_H, corner_radius=0)
        self._wrap.grid(row=1, column=0, columnspan=4, sticky="ew")   # column 3: the owner's pin button
        self._wrap.grid_propagate(False)
        self.graph = graph_factory(self._wrap)
        self.graph.place(relx=0, rely=0, relwidth=1, relheight=1)

    def head_frame(self):
        """Where the owner adds header controls (row 0, column 3 is free)."""
        return self

    def set_value(self, text: str, color: str = T.TEXT, tag: str = "") -> None:
        if self.value.cget("text") != text or self.value.cget("text_color") != color:
            self.value.configure(text=text, text_color=color)
        if self.tag.cget("text") != tag:
            self.tag.configure(text=tag)


class RamList(_Graph):
    """The "what else uses the RAM" list, drawn on ONE canvas: per row a colour dot, the name, the process count, a
    thin bar (share of the biggest row) and the size. One canvas instead of ~50 CustomTkinter widgets (each its own
    canvas) keeps opening the list and every relayout of the window cheap. `rows` holds what is drawn (tests read
    it): dicts with color, name, count, frac, value, muted."""

    def __init__(self, master, row_h: int, bar_w: int, value_w: int) -> None:
        super().__init__(master)
        self._empty = None
        self.row_h, self.bar_w, self.value_w = row_h, bar_w, value_w
        self.rows: list[dict] = []

    def set_rows(self, rows: list[dict]) -> None:
        if rows == self.rows:
            return
        n_changed = len(rows) != len(self.rows)
        self.rows = [dict(r) for r in rows]
        if n_changed:
            self.configure(height=max(1, round(len(self.rows) * self.row_h * self.scale())))
        self.redraw()

    def _paint(self, w: int, h: int, s: float) -> None:
        rh = self.row_h * s
        body, cap = self._font(T.ui_family(), T.FS_BODY, s), self._font(T.ui_family(), T.FS_CAPTION, s)
        bold = body + ("bold",)
        x_value = w                                        # right edge of the size column
        x_bar1 = w - self.value_w * s
        x_bar0 = x_bar1 - self.bar_w * s
        bar_h = max(2.0, round(4 * s))
        for i, r in enumerate(self.rows):
            cy = i * rh + rh / 2
            d = 4 * s
            if not r.get("muted"):
                self.create_rectangle(0, cy - d, 2 * d, cy + d, fill=r["color"], outline="")
            self.create_text(2 * d + 8 * s, cy, text=r["name"], anchor="w", font=body,
                             fill=T.TEXT_MUTED if r.get("muted") else (T.TEXT if r.get("app") else T.TEXT_2))
            if r.get("count"):
                self.create_text(x_bar0 - 8 * s, cy, text=r["count"], anchor="e", font=cap, fill=T.TEXT_MUTED)
            if not r.get("muted"):
                y0, y1 = cy - bar_h / 2, cy + bar_h / 2
                self.create_rectangle(x_bar0, y0, x_bar1, y1, fill=T.RAISED, outline="")
                fx = x_bar0 + (x_bar1 - x_bar0) * max(0.0, min(1.0, float(r.get("frac") or 0.0)))
                if fx > x_bar0 + 0.5:
                    self.create_rectangle(x_bar0, y0, fx, y1, fill=r["color"], outline="")
                self._round_ends(x_bar0, y0, x_bar1, y1, bar_h / 2)
            if r.get("value"):
                self.create_text(x_value, cy, text=r["value"], anchor="e", font=bold, fill=T.TEXT_2)
