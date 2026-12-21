# Deleting a Strata model: the rules

Status: approved by the owner and built (`strata_delete.rs` in core, system and app).

## Why it needs its own rules

A llama.cpp model or a Basalt pack is one file. A row on the Strata tab is a launcher (`run-*.bat`), and its run config
names several things:

- two large `.gguf` files, sometimes named by the first part only (11 to 51 GB each on this PC)
- a pack folder (0.8 to 3.4 GB)
- small helper files (expert profile, MTP runtime) that several models use

Launchers share files. Of the 8 run configs on this PC, the Q4 and the Q8 model are each started by two launchers (the
normal one and the 512K one).

## Rules

1. **Only the `.gguf` files the launcher's run config names are deleted,** plus the other parts of a split file when
   it names the first one (the two Swift launchers name part 1 of 2). That is nearly all of the space the launcher uses.
   Files next to them that no run config names stay: the Q6 and Q8 folders each hold an unused part 1 (28 and 38 GB).
2. **The pack folder, helper files, run config and launcher stay** (rule 7 is the one exception). Deleting a folder
   means deleting whatever is in it, which breaks the app's rule of removing only files the user was shown. The launcher
   then shows "Model files missing" and can't be used until the files are back.
3. **The question lists everything:** each file with its size and folder, the total, and every other launcher that
   uses any of them ("Also used by run-...-512k.bat, which will stop working"). A file whose data has another name on
   disk (a hard link: the Q6 and Q8 models share their part 2 that way) is marked as freeing nothing, and a launcher
   that uses the other name is not listed: it keeps working.
4. **Refused, with nothing deleted, when:**
   - any launcher that uses one of the files is the one Strata is set to start, in use or parked
   - any Strata is running (its command line names a run config, not the files, so every file counts as in use)
   - a launcher or run config in the Strata folders can't be read (it might use the files too); one that does not
     exist, on a drive that is there, can start nothing and does not count
   - a file is named by a relative path, is a link, is read-only, or has changed since the question was shown
   - a file is in the llama.cpp models folder (delete it on that tab)
5. **All files are checked before the first is deleted,** and each is checked again right before its own removal, with
   the same single-file delete as today. If one fails part way, the app stops and says which files went and which stayed.
6. **Deleting is permanent,** as on the other tabs.
7. **A launcher whose model files are all gone can be removed itself** (the owner's decision, 2026-12-21): the
   `run-*.bat`, then its run config when that is `strata-*.json` of the same name in the same folder and no other
   launcher names it. Nothing else goes: the pack folder and the helper files stay. Rules 4 to 6 hold here too: not the
   launcher or run config Strata is set to start (in use or parked), not while a Strata runs, not while another launcher
   cannot be read. A model file that only cannot be reached (its drive is not there) is not gone, and a run config that
   names no model file is no proof that one is missing. Every model the run config names counts, also one the row does
   not show (a draft model).

The llama.cpp tab follows along: a file of its folder that Strata is set to start stays, and while Strata runs so does
every file a launcher uses.

## What the app can't know

It only sees launchers in the Strata folders it is set to use. A launcher kept somewhere else, or another program that
uses the same `.gguf`, would lose its model. The question says so.

## Tests before it ships

Fake files only, with a break-one-line check for each refusal in rule 4, for the shared-file list, and for a delete that
fails on the second file.
