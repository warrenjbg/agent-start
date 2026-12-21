# Agent Start (Rust) - UI design

The owner's chosen design for the Rust app's windows (2026-12-15). It replaces the current look completely
(a redesign, not a refinement): treat the old `ui/*.slint` look as what to move away from. Built with Slint's
software renderer only, so every effect here must be cheap: flat fills, 1 px borders, rounded corners, short fades.

Direction, in one line: a calm, crafted tool (in the spirit of Linear / Raycast) that answers "is the model up,
which one, how much room is left" at a glance, follows the Windows light/dark setting, and saves everything on change.

## Choices the owner made

| Area | Choice |
|---|---|
| Accent | Mono: a cool off-white in dark (`#dfe3ec`), near-black in light (`#2a2c35`). No hue accent |
| On/off | One full-width button inside the engine block: "Turn on" filled with the accent; "Turn off" neutral fill with a red power icon only; "Cancel" neutral while loading or stopping |
| Engine block | The only raised surface on Overview, "corners" layout: the state top-left, the engine and its fact top-right, the model name centred (the only centred thing), then the button |
| Sections | Everything below the engine block sits on the window background, separated by 1 px dividers |
| Bars | Thin (6 px), segments 2 px apart, radius 2, each with a text legend under it: **always exactly one line, and nothing added under it** (when room runs out, the Apps entry elides first) |
| Speeds | Inline rows: label left, recent history (7 bars) in the middle, number right |
| Density | Comfortable |
| Navigation | Bottom bar with icon + label: Overview, Models, History, Settings. One window with four views, instead of separate windows |
| Theme | Follow the Windows app theme (light/dark) by default, both designed, switching live; Settings > Theme can fix Light or Dark (state.json `theme`) |
| Pins | Each stat can be pinned (always shown, open); the unpinned ones sit together in one group under a quiet row, a chevron alone, centred, that opens and closes the whole group. Drag a stat anywhere on it; across that row it pins or unpins |

Impeccable (impeccable.style) was used as the critique; it agreed with all of the above except the centered engine
block (it prefers one left alignment line). The owner chose centered; keep it centered.

## Tokens

All colours, sizes and durations are named tokens in one `agent-start/ui/theme.slint` global, with a dark and a light
set. No literal colours anywhere else.

| Token | Dark | Light | Use |
|---|---|---|---|
| `bg` | `#0e0f12` | `#f7f7fa` | window background |
| `surface` | `#17181c` | `#ffffff` | the engine block, menus, the model switcher, inputs |
| `border` | `#24262c` | `#e1e2e9` | surface borders, nav bar top line |
| `divider` | `#1d1f24` | `#e6e7ee` | section dividers |
| `text` | `#e7e8ee` | `#1b1c22` | main text, numbers |
| `text-2` | `#b6b9c7` | `#3c3f4c` | status word |
| `muted` | `#8d91a3` | `#62667a` | labels, units, legends, inactive nav |
| `track` | `#1d1f24` | `#e6e7ee` | empty part of a bar |
| `accent` | `#dfe3ec` | `#2a2c35` | Turn on fill, the engine's share of a bar, newest history bar, active nav, pinned pin |
| `on-accent` | `#0e0f12` | `#ffffff` | text/icon on the accent |
| `neutral-fill` | `#24262c` | `#eceef3` | Turn off / Cancel / secondary buttons |
| `apps` | `#656a7e` | `#7f8396` | other apps' share of the memory bar |
| `second` | `#6c7080` | `#7f8396` | second segment (context replies), idle bars |
| `history` | `#30333f` | `#d9dbe4` | older history bars |
| `ok` | `#4fbf8a` | `#23784f` | serving dot |
| `warn` | `#e0a84a` | `#8f6208` | loading dot; a bar and its number when nearly full (video memory > 90%) |
| `danger` | `#ef6b63` | `#c63d36` | the power icon on Turn off, errors |

Colour is never the only signal: every coloured segment has a legend, every state a word.

Type: Segoe UI Variable (fallback Segoe UI), tabular numerals for every changing number.

| Role | Size | Weight |
|---|---|---|
| model name, page titles | 14 px | 600 (semibold) |
| numbers | 13 px | 400 |
| body / buttons | 12 px | 400 (buttons 600) |
| labels, legends, status line, second lines | 12 px | 400 |
| nav labels | 11 px | 400 (active 600) |

Sizes are logical pixels: at 125% / 150% Windows scaling the window is drawn 1.25x / 1.5x larger (checked in the
picture test).

Spacing on a 4 px grid: window padding 16, engine block padding 12, gap in the block 12 (name/status 2),
sections 13 top and bottom with a divider between, legend 6 below its bar. Radii: block 10, buttons 8, bars 2.
Window width 330 px (logical); height fits the content on Overview; Models, History and Settings are 560 px
and scroll.

**Frame:** the native Windows frame stays (snap, drag, minimise, close), recoloured through DWM: dark title-bar mode
follows the theme, caption colour `bg`, border `border`, caption text `text-2`, rounded corners, no maximise button.
Applied again when the theme changes.

Motion: 150 ms ease-out (`cubic-bezier(0.16, 1, 0.3, 1)`) for hover, press and colour changes; 200 ms for the Models
strip, the unpinned stats' group opening and view changes (fade only, no sliding); exits faster than entrances. Nothing
pulses or loops; the status dot never blinks. Honour Windows' "Animation effects" off: no motion, only the state change.

## Overview

Top to bottom:

1. **Engine block** (raised), "corners" in every state: top-left the state, a dot and a word (muted Off, `warn`
   Preparing / Loading / Stopping, `ok` Serving, `danger` errors); top-right, muted, the engine and the one short
   fact ("Strata", "Strata · up 2h 14m", "Strata · 0:42" while loading, "Strata · exit code 0x…"); in the centre the
   model name with its selector chevron (opens the model switcher), the only centred thing; then the full-width
   button. While loading, the bar and one line under it ("experts into RAM · about 45 GB · usually 1:05"). An open
   question replaces the button. Nothing says what Turn on will close: the close-apps list opens at Turn on when it
   will.
2. **Memory**: label "Memory", number "21.0 of 32 GB"; bar segments engine (accent), apps (`apps`), free (track);
   legend "Strata 9.6 · Apps 11.4 · Free 11.0". Off or preparing, when the model's need is known: the would-be model
   drawn on the bar right after the apps, as wide as its need, as a 1 px outline (accent; chosen over a faint fill,
   which sat too close to the track), the free track after it. The legend stays one line, Apps, Model, Free: "■ Apps
   18.2 GB  ⬚ Model ~42 GB  Free 45.8 GB" (a hollow swatch for Model, Free as bare words while the model is shown).
   Free is always what is free right now, never what would be left after the model; when the model fits, the pointer
   on it (its legend entry or its outline) swaps Free's place to "Free after 10.6 GB", in a slot as wide as the wider
   wording, so nothing moves. Short: the outline takes all that is free, in `warn`, "⬚ Model ~31 GB · 2.4 GB short
   Free 29.2 GB"; may read from the SSD: its need in `warn`, "· may use SSD". Entries are 8 px apart. When the line
   would not fit with the Apps entry whole, the model's words go short first ("Model ~31 GB −3 GB", the shortfall
   rounded up; "· SSD"); Apps elides only after that; Free stays whole. Unknown: nothing drawn
   (core::breakdowns::model_bar). When Memory sits in the closed group, only a model that does not fit says so under
   the engine block ("~4.0 GB short of RAM"). Loading and serving: the engine's real segment, as before.
3. **Video memory**: one segment; `warn` for the number (and a plain bar) above 90%, else `second`; no extra
   "Nearly full" line.
4. **Context**: segments prompt (accent) and replies (`second`) where the engine reports the split;
   one "used" segment where it doesn't. Legend "Prompt 78.9k · Replies 17.5k".
5. **Speeds**: three inline rows, "Generating", "Reading prompt" and "First token", 7-bar recent history (newest in
   accent), number "41 tok/s"; First token is a wait ("0.84 s"), so a taller bar is a slower answer.

The pinned stats come first, in the user's order, always open. Under them one quiet header row, a muted chevron
centred on it (no words; spoken as "Show 3 more stats" / "Hide stats"), opens and closes the group of unpinned
stats (state.json `stats_expanded`); inside it each stat shows in full with its pin. No pinned stat: everything sits
in the group; all pinned: no header. Dragging a stat across the header pins or unpins it. Off and loading: Context
and the speeds keep their header with a muted "—" (Context also an empty bar), not a sentence.

Warnings (GPU fit, errors, update available) appear as one line under the engine block in `warn` / `danger`
text with a word, not as banners or extra boxes. Low-RAM mode is not one of them: the block's corner and its amber dot
name it, and Memory's open list says why (and the fix the engine log names). What a start closed ("Closed Discord ·
freed 2.4 GB") shows while it loads and goes once it serves. Settings > Turning on > "Ignore Low-RAM mode" hides the
corner's words, the amber dot and the "may read from SSD" line (state.json `ignore_low_ram`).

**Pins:** each stat's label row carries a pin at the right, `muted`, `accent` when pinned, hit area at least 28 px.
It shows only while the pointer is over that stat or the stat has the keyboard's focus (a 150 ms fade, none with
animations off). Hidden, its place closes: the number sits flush with the bar's right edge and slides left (150 ms
ease-out, instant with animations off) to make room when the pin shows. Where a stat sits says whether it is pinned.
Saved in `state.json` `pinned` (same field and values as today).

## Models, History, Settings

Same tokens and rules. Lists are rows with dividers, not cards: name on one line, a quieter second line, a small muted
badge for "in use" / "current". No dense run-on lines: a second line holds two or three facts at most. Sub-pages
open in place with a back chevron and the page title (14 px semibold); a click on the bottom bar returns to a view's
first page.

**Models.** The engines as a segmented control at the top (Strata, llama.cpp, Basalt); the page opens on the one in use,
and looking at another does not switch to it. Header: the folder's name (14 px semibold; Strata: "Launchers"), then
muted "3 models · 24.9 GB · 212 GB free" ("3 launchers"); at the right a refresh icon button (tooltip and accessible
label "Refresh the list") and, llama.cpp only, a secondary "Download" button that opens the Hugging Face download as a
sub-page. Under it a filled button "Sort by Drive" with a chevron; it opens a menu of Name, Size, Speed, Quant and
Drive, each with what it does ("Largest first"), the picked one ticked (state.json `models_sort`, for every engine; Up
and Down change it from the keyboard). Every order but Name divides the list under headings: a filled band across the
list (14 px semibold, "2 models" at the right), never a thin line, which reads as one more row divider: the favourites
first, then "C: drive", "8-bit", "30 to 60 GB" or "50 to 100 tok/s", the unknown ones last. The speed is the usage
history's average, only when it is surely this model's; by speed each row says its own. Rows on dividers, no boxes,
favourites first: the name; the state ("In use", "Selected", or "Last used" for the model of an engine that is not in
use), the size, and one fact (the precision read from a .gguf's name, or Strata's launcher file). A Strata model's size
is its pack folder and .gguf files, each once; unreadable: no size. A favourite has a small filled star beside its name
(state.json `favourite_models`). While the pointer is over a row or it has the keyboard's focus (a ring; Enter uses it,
O opens its folder, Delete asks, F stars it), a strip unfolds under it (200 ms): "Use" (never for the current model, not
while the engine starts or stops), "Open folder" (File Explorer with the model's file selected), the star and a red
delete icon, side by side as one group from the left. The model an engine is set to start has no delete: the strip says
why and what to do. None has one while a switch is on its way. A delete is asked over the dimmed window ("Are you sure
you want to delete …?"), naming the file and size, with Keep and a red Delete for good (Escape or a click beside it
keeps, no key says yes, and the red button waits 0.4 s so a double click on the bin is no answer). A Strata launcher's
question lists every file with its folder and size, what it frees, and the other launchers that stop working
(docs/strata_delete_rules.md); with a file gone its row says "Model files missing" and has no Use. Use on another
engine's model switches the engine too; while one serves it asks in place first ("Turn off and switch"), and the new one
is not started. The download page: the repo field and List in one row, the files as ticked rows on dividers, a thin
progress bar with "1.2 of 2.5 GB · 41 MB/s · about 3 min left" under it, the buttons at the right with Download last.
Strata launchers that differ only in what can be set here (the context, the sampling values) are one row; any other
difference keeps them apart (a folder named through a link, as `terminal\current`, is the folder it leads to).
The second line names the sampling values that are set ("repetition penalty 1.07", two at
most, then "3 more"). A row that can choose its context (Strata, llama.cpp and Basalt) has a "Context 512K" menu on the strip's
second line. A row that can choose pictures (Strata, llama.cpp and a Basalt pack that supports them) has a
"Pictures" switch beside Context and Tuning; the switch is labelled with the model and also responds to V while its
row has focus. Off, the switch has a `muted` outline (3:1 on the raised row too). A llama.cpp row names the projector
file under it ("Pictures use mmproj-…gguf"): the one named after the model when there is one, else the folder's first.
A Basalt pack supports pictures when its section table has a vision part (unknown counts as yes); switching to one
without it takes pictures off. A pick not used yet shows on the second line ("Pictures on → off"), strip folded or not.
Without a size set, Context says "Auto" (llama.cpp) or "Default" (Basalt: a fixed size that depends on the model).
The pick counts with Use; on the model in use the button is Restart (Save while off). Beside Context,
Tuning (Strata) unfolds the sampling values in the row: a name, a field and − / + per line, a wrong value said in red
under its line, the Resets last. An empty field shows the model's own default in `muted`, read from the launcher's
Strata (core `strata_defaults`), or "Default" when it is not known; a set one has a reset icon left of it. "Reset all
to defaults" shows while a value is set, "Reset to the launcher's values" while the file has others than are shown. It stays open when the pointer leaves, and its values wait for Use
or Restart like the context. A context picked and not used yet shows beside the name as "256K → 512K context". What is
picked stays when the page is left, until it is in place.
Check fit (every engine) sits on its own line under Context, Pictures and Tuning: a `kind 1` button, never on a timer.
It checks the settings the row would start with, a pick not used yet included. While it runs the button is Cancel with
"Checking… up to a minute" in `muted` beside it ("Stopping…" until the worker has ended), and the strip stays open. The answer goes
under it, in the row: the verdict in `fs-body` 600 (`text`; `warn` for "~4.0 GB short" and "Reads from SSD"; `danger`
for "Does not fit"), then VRAM and RAM lines (a 44 px `muted` label, the figures in `text-2`: "about 15.9 GB needed ·
15.9 GB free", or "not known" when the source does not say), "Context up to 32,768 tokens" when the engine says it (llama.cpp: "… fit in VRAM"), the source in `muted` ("Measured on this PC,
21 Dec · 3 runs", "Estimated by Basalt", "Estimated from Strata's rules") and its reasons under it. A failed check is
one `warn` line, "Couldn't check · <why>". While any engine is on, starting or stopping the button is disabled and
"Turn the engine off to check" stands beside it; an answer from a planner goes when an engine starts, one read from
files stays with "Free memory as it was before the engine started". Another Context or Pictures choice, another tab,
or Cancel clears the answer; one check at a time on the whole page.
Restart asks first, in the strip's place: why it is needed, "Don't ask again" (state.json `ask_before_restart`; Settings
> Turning on > "Ask before restarting the model" takes it back), Restart and Not now. While a reply runs the question is
When it's done / Restart now / Not now instead. From then on the row says where the restart is, pointed at or not: turning
off, loading with a thin bar, "Restarted. Your changes are in use.", or in `danger` why not. The outcome goes when the
page is left. The Overview says "restart" for it too; "switch" is for another model.

**History.** The range (7 days / 30 days / All) as a segmented control at the top; "Model", a menu of all models or
one to look into (everything below is then that model's); two rows of three figures (Tokens out, Requests, Served;
then the averages Generating, Reading prompt, First token, "–" where not measured) and a muted line with the GPU
energy and the served time it covers; the bar chart (newest bar in the accent, the hovered day lighter and named under the chart);
"By day": one row per day (day name, muted "42 requests · 41 tok/s", tokens out right, chevron). A day opens its own
page: the same six figures, its models as rows (a click opens that model's history), and under Details tokens in, GPU
energy with the time it covers, tokens per Wh and a note on what the energy counts.

Hermes left alone (it is set to use another provider or server) is not a message on the Overview: the line under
"Keep Hermes' default model in step" in Settings says why.

**Settings** is a start page plus sub-pages, as Windows Settings: "General" with the everyday things (Theme:
System / Light / Dark, Start with Windows, Keep running in the tray, Tell me when a reply finishes), then "More settings": five rows, each
with a muted one-line summary and a chevron - Turning on (ask which apps to close, Protected apps as a page of its
own with a remove × per row, "Add an app", "Add a running app", ask before restarting the model, reopen closed apps,
restart after a crash),
Automatic actions (when a game starts, memory runs low, that app closes, idle; the programs that are not games),
Engine (paths, models folder, port, arguments; inline validation), Hermes (default model, context breakdown, the
alias), Updates and about. Settings always opens; while the engine starts or stops only the Engine page waits
(its fields greyed, one muted line: "You can change these once the model is on or off."). Sub-page rows are short: label left, a
plain-text selector (the value and a chevron; its choices open as a list under the row) or a switch right; a
switch's description is a muted second line under its label. Everything saves on change with a small "Saved" line;
a refusal shows under its field. Destructive actions ask in place.

## Checks before a window is done

Offscreen picture in both themes and every state (serving, loading, off, error, empty); RAM measured; 0 MB VRAM;
text contrast at least 4.5:1 (body) and 3:1 (controls, bars against the track).
