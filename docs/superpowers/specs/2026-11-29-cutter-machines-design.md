# Cutter machines and registration mark size

Two things for the next version, asked for together: Umber should find
whichever Silhouette is plugged in and drive it correctly, on as many machines
as it can, and the registration marks should have a size the artist sets.

## Why

0.1.10 looked for one product id, the Portrait 3's. The artist's machine is a
Portrait 4, so the log said "Found a Silhouette" and then "No cutter was found".
0.1.11 opens both, and drives the Portrait 4 as a Portrait 3: 203 mm across
where it reaches 216, and mat `TG3` (8 by 12 inches) where its own mat is 8.5 by
12, `TG11`. Every difference between machines is a line like that, and a list of
two is the wrong shape for it.

## Goals

- Find every Silhouette on USB, name it, and say whether Umber drives it.
- Plan the job for the machine that is there: its width, its mats, its tools,
  its pressure ceiling.
- Show the machine in the dialog as soon as the dialog opens, and keep that
  current when one is plugged in or switched off, with no button to press.
- Let the artist set how long the registration marks are.

## Not goals

- Bluetooth. Other platforms than Windows.
- Driving a machine by guessing. A Silhouette whose id is not in the table is
  named as unknown and not sent anything.

## What is known

All from inkscape-silhouette's `Graphtec.py` (GPL-2.0-or-later), reimplemented.

**Twenty machines, three families of conversation.**

| Family | Machines | What differs |
|---|---|---|
| Cameo 4 line | Cameo 4, 4 Plus, 4 Pro, 5, 5 Plus, Pro Mk II, 5 Alpha, 5 Alpha Plus, Portrait 3, Portrait 4 | This is what Umber sends today. Width, mat, one tool holder or two, pressure ceiling (40 on the Alphas, 33 otherwise), four marks on three of them |
| Cameo 3 | Cameo 3 | Same commands, different order, no acceleration |
| Older | Portrait 1 and 2, Cameo 1 and 2, Silhouette SD, Craft Robo | `!speed`, `FXpressure`, `FC18`, a media command, no mat command, speed tops out at 10 |

The Alphas answer to a different USB vendor id, `3844`.

**Mats.** `TG1` 12 by 12, `TG2` 12 by 24, `TG3` 8 by 12, `TG8` 15 by 15, `TG9`
24 by 24, `TG11` 8.5 by 12, `TG0` none.

**Registration marks.** The machine is told the mark length (`TB51`, in
twentieths of a millimetre, 400 today) and the line thickness (`TB53`, 10
today). Silhouette Studio's defaults are 20 mm long, 0.5 mm thick. No source
found states Studio's limits. The Portrait 4 manual says only that marks that
are too small may fail to scan; users report 5 mm as unreliable, 8 mm and
10 mm as working, and advise a thicker line on a shorter mark.

## Approaches

1. **A table of machines in `umber-core`, and the job planned against a row of
   it.** One `Machine` per product id: name, family, width, mats, tool holders,
   pressure ceiling. `Job::plan` takes the machine. Detection is reading USB ids,
   with no conversation. Chosen.
2. **Ask the machine.** Open whatever Silhouette is there and read the model out
   of the firmware reply. It needs a conversation before anything is known, so
   the dialog cannot show the machine until Check connection is pressed, and a
   machine that is busy cannot be named. Kept as a cross-check only: where the
   firmware reply names a different model from the USB id, the log says so.
3. **Let the artist pick the model from a list.** No detection to get wrong, and
   a wrong pick sends a Cameo's width to a Portrait. Kept as nothing.

## Design

**The table.** `umber_core::machine`: `Machine { vendor, product, name, family,
width_mm, mats, holders, max_pressure, quad_marks, tried }`, and
`Machine::ALL`. `Family` is matched exhaustively wherever a command is chosen.
`tried` is false for every row but the ones somebody has cut with, and the
dialog says "not yet tried on this model" where it is false.

**Detection.** `cutter::detect()` lists every device interface of the USB
printing class whose vendor is one of the two, and answers a `Found` for each:
the `Machine` row, or `Unknown { vendor, product }`. It opens nothing, so it is
cheap enough to run when the dialog opens and on a slow timer while it is up
(once a second, only while the dialog is open and no job is running).

**The dialog.** A card at the top: the machine's name, its cutting width, the
mat it will be told about, and a state (ready to check, not found, in use by
another program, unknown model). Two machines plugged in gives a picker.
Check connection and Send are disabled, with the reason, when there is no
machine Umber drives.

**The job.** `Job::plan(doc, role, settings, machine)`. The width limit and the
`Z` boundary come from the machine. The mat is chosen from the machine's mats:
the smallest that holds the page, or none. Machines with two holders are sent
the tool select. Pressure and speed are clamped to the family's range. The
Cameo 3 and Older families get their own setup blocks, pinned as literals like
the first.

**The page check moves.** `Marks::for_page` refuses a page as too wide for a
203 mm cutter. Width is the machine's, so that refusal moves to `Job::plan`,
where the machine is known, and the page check keeps only "too small".

**Mark size.** `Document::marks` becomes `Option<MarkStyle>` with `length_mm`
(and the thickness that goes with it), saved on `<image>` beside
`umber-regmarks`. A file with the flag and no size reads as 20 mm, which is
what it was written with. Switching the marks on opens a small pop-up with one
rail for the length and the keep-clear corners redrawn as it moves. The same
rail is in the cutter dialog. `Marks`, the print sheet and `TB51` all read the
one value.

Range: **8 to 20 mm, default 20**, thickness 0.5 mm, rising to 1 mm below
12 mm. This is a guess at safe ground and is the first thing to correct once
Studio's own limits are known.

## Open, and the artist's to answer

- **Studio's limits for mark length, thickness and inset.** They are on the
  Registration Marks tab of Silhouette Studio and nowhere on the web.
- **Older machines.** Sending the Cameo 3 and Older conversations is sending
  commands nobody here has seen a machine accept. The choice is to ship them
  marked untried, or to name those machines and refuse until somebody with one
  asks.

## Testing

The table against the reference's ids, widths and mats as a literal. Detection
from paths, as `is_cutter` is tested now. Every family's setup block as a
literal. Mat choice for each paper on each machine. The mark length through the
overlay, the PDF and `TB51` from one value. None of it reaches a machine.

## As built

Three things differ from the above.

- The mark length runs from **5 to 20 mm**, not 8 to 20. Graphtec's CE5000
  manual gives 5 to 20 mm for the same sensor family and nothing found gives a
  reason to stop at 8.
- There is no `MarkStyle`. The document keeps `marks: bool` and gains
  `mark_mm: f32`, and the file writes `umber-regmark-mm` beside the flag only
  when it is not 20. A second field is what leaves every existing reader of
  the flag alone.
- The job gained an **alignment**, `JobSettings::nudge`, after the first real
  cut landed too far right. It is not in the design because the design was
  written before that cut.

