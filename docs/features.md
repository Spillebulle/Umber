# Umber's features

The long form of the modules in the [README](../README.md).

## Brushes

**258 presets ship with Umber**, grouped by what they *do*. Pencils, inks,
markers, charcoal, paint, watercolour, airbrush, blenders, erasers, texture,
foliage, effects. Not by which pack they came from.

Every row draws **a real stroke made by the real brush**, with a loop and a
taper in it, so a rake, a chisel or an angle-following brush looks like what it
is instead of like a flat bar.

196 are the whole of
[mypaint-brushes 2.0.2](https://github.com/mypaint/mypaint-brushes). Another 56
come from CC0 and CC-BY Krita packs: 32 of those stamp a **bitmap tip** rather
than an ellipse, and 6 paint through the author's own **paper texture**. Six are
Umber's own. Each keeps its author and licence; [`brush-sources.md`](brush-sources.md)
records every one.

Blenders work. A smudging brush picks colour up off the canvas and carries it,
and scrubbing back and forth blends its own wet paint. **A brush can carry its
own blend mode**, so a marker multiplies into the paper and a highlighter
screens, without putting the layer they land on into that mode.

### Bring your own

**Import brushes…** reads nine formats:

| Format | From |
|---|---|
| `.myb` | MyPaint |
| `.gbr`, `.gpb` | GIMP and Krita stamps |
| `.gih` | GIMP animated brushes, one preset per cell |
| `.vbr` | GIMP parametric brushes, reproduced *exactly* |
| `.kpp` | Krita presets |
| `.bundle` | Krita resource bundles: a whole pack at once, tips and all |
| `.abr` | Photoshop 1, 2, 6.1 and 6.2 |
| `.sut`, `.sutg` | Clip Studio Paint sub-tools, a group arrives whole |
| `.ron` | an Umber library |

A brush leaning on something Umber cannot render is imported **anyway**, and you
are told what was dropped. An approximation of a brush you chose beats a
refusal.

### Make your own

**New brush** starts from scratch, and any brush can take a bitmap stamp: one
from your library, a picture you import, or one you **draw yourself** on a
canvas Umber sets up for it. Stamps and paper textures have a library of their
own, and a paper is previewed tiled so you can see whether its edges meet.

The editor reaches every field a brush has, across six sections: Tip, Dynamics,
Inputs, Scatter, Texture and Blending.

Pressure is not the only thing driving them. Speed, how far into the mark you
are, direction and a throw of the dice per dab can all reach size, opacity,
hardness, scatter, ellipticity, angle and colour.

### Change one mid-painting

**Brush tweaks** puts six rails where you can reach them while a picture is
under way. Size and opacity are above the canvas already.

All eight take a keyboard pair too. They change the brush in your hand and not
the brush you saved, so picking any brush puts its own settings back.

## Layers

Blend mode, opacity and visibility, plus:

- **Masks.** Greyscale coverage that hides and reveals without touching a pixel.
  Paint the layer or paint its mask; the eraser reveals.
- **Clipping.** A layer that only shows where the one below it does.
- **Locks.** No strokes, transforms or clearing until it comes off, and the
  controls go quiet rather than ignoring you.
- **Link groups.** Up to six colour-coded sets that move through the stack
  together.
- **Folders.** Group, nest, fold shut. A folder's eye and lock reach everything
  inside it, and it travels with its contents.

Every row shows **what is actually on that layer**, scaled to fill the chip
rather than the whole canvas shrunk into it, so a sketch on a large canvas is
still legible. Tick as many rows as you like and show, hide, lock, link, group
or delete them all at once.

Drag a layer sideways as well as up and down to nest it. A dashed outline shows
where it lands, and at what depth, before you let go.

### Vector layers and the Path tool

**Vector layers** hold lines rather than paint, for a sticker cut or a plot.
Select something, choose Cut path from selection or Plot path from selection on
the Edit menu, and its outline becomes a closed line on a vector layer. The line
is drawn over the canvas and is never part of the picture, so it stays out of
your exports. It saves with the document and undoes like anything else.

The **Path tool** (`P`) draws those lines by hand. Click for a corner, drag for
a curve, and click the first point to close the path. Switch to Edit to move
points and handles, add a point on a line, or make a point a corner or smooth.
Each path is either Cut or Plot, and you can switch it at any time. Smoothing,
on the strip at the top, fits a picked path again with fewer points.

Ctrl-click chooses several points of a path, or sweep the Select tool over them.
Drag one and they all move, Delete removes them, and the Transform tool (`T`)
scales and turns them. This works on traced paths as well as drawn ones.

**Trace outline**, on the Edit menu, draws a smooth cut or plot line round
everything you have painted, standing off by a margin you set in pixels or read
in millimetres. Each piece of artwork gets a line of its own.

## Print and cut

Umber can make stickers with a **Silhouette cutter**. Draw the cut lines on a
vector layer with the Path tool or Trace outline, then switch on
**File, Registration marks** and set how long the marks are. Keep artwork out
of the three outlined corners, because that is where the cutter looks.

**File, Export print sheet…** writes a PDF of the picture at its real size,
with the marks on it. Print it at 100%, with no fit to page, or the cuts will not
line up.

Load the printed sheet and choose **File, Send to cutter…**. Umber finds the
machine that is plugged in and shows which one it is. Pick Cut or Plot, the
pressure, the speed and the number of passes, say whether the sheet is on the
cutting mat, and send. **Check connection** asks the cutter who it is without
moving anything; start with that, then a pen on plain paper. Close Silhouette
Studio while Umber uses the machine.

If the cuts land a little to one side of the print, **Move right** and
**Move down** shift every cut to match. If they are right at the top and drift
off lower down, **Lean right** corrects that. Umber remembers all three.

| Family | Machines |
|---|---|
| Portrait | Portrait, Portrait 2, Portrait 3, Portrait 4 |
| Cameo | Cameo, Cameo 2, Cameo 3, Cameo 4, Cameo 4 Plus, Cameo 4 Pro, Cameo 5, Cameo 5 Plus, Cameo 5 Alpha, Cameo 5 Alpha Plus, Cameo Pro Mk II |
| Older | Silhouette SD, Craft Robo CC200-20, Craft Robo CC300-20 |

## Colour

Four ways to pick one. The triangle and the square inside the hue ring can each
be turned to whatever angle you like to work at, and each keeps its own.

| Wheel, triangle | Wheel, square | Saturation / value | Sliders |
|---|---|---|---|
| ![The wheel with a triangle](images/picker-wheel.png) | ![The wheel with a square](images/picker-wheel-square.png) | ![The saturation and value square](images/picker-square.png) | ![The sliders](images/picker-sliders.png) |

A fifth mode, **Harmony**, marks the complement, triad, either tetrad, analogues
or split-complement of the hue you are on and lets you take one with a click.
The angles are the RGB colour wheel's, so the complement of blue is yellow here
rather than the orange a paint-mixing wheel gives you.

The **Palette** module keeps the colours you want to come back to. Click a slot
to store what is in hand, and save a whole set into a library. A pencil in the
header unlocks adding, renaming and rearranging, so a colour is hard to lose by
accident.

Palettes are plain GIMP `.gpl` files in a folder of their own, so anything that
reads them can read yours. Umber also opens `.ase`, `.aco`, `.pal`, `.hex` and
Paint.NET's `.txt`, and there is a box you can paste a list of hex codes into,
which is what a Coolors link or a palette copied out of a chat actually is.

## Text

Type in any font on this machine and place what you set on the canvas, where the
transform tool moves, scales and turns it before it goes down. A text layer stays
text: reopen the document and you can still fix the typo.

| | |
|---|---|
| Fonts | every one installed, plus a folder of your own if you point Umber at one |
| Shaping | kerning, ligatures and mark positioning, so a word joins up rather than coming out as loose letters |
| Lines | break where you break them |
| Set | family, style, bold, italic, colour, size, line spacing, tracking and alignment |
| Bold and italic | a family's own faces, never a fake slant or a smeared outline. Umber says so when a family has neither |

Placing it works exactly like a paste, so `Esc` abandons it and one undo takes
it back off.

## Selections and moving things

**Select** marks out where edits may land: rectangle, freehand lasso, or polygon
point-to-point. Everything the brush and eraser do is clipped to it, antialiased
edges included, so a diagonal is a diagonal rather than a staircase.

Hold `Shift` to add to a selection, `Ctrl` to take away, and both to keep only
where the two overlap. A **feather** softens the edge by as many pixels as you
ask for.

Three buttons sit just above the marquee: **deselect**, **copy** and **cut**.
They stay on screen even when the selection is scrolled half out of view.

**Transform** picks a region up and lets you move, scale and turn it before
putting it down:

| | |
|---|---|
| Drag inside the box | Move it |
| Drag a corner or edge | Scale it; the opposite handle stays put |
| `Shift` while scaling a corner | Keep the proportions |
| Drag outside the box | Turn it |
| `Enter` | Put it down |
| `Esc` | Throw the move away |

Nothing touches the layer until you put it down. Abandoning costs nothing, and
undoing restores both where the pixels went **and** the hole they came from, in
one step.

Copy, cut and paste work across tabs, and with the rest of the machine. A
screenshot pastes straight in, and a region copied out of Umber can be pasted
anywhere else. On Linux that lasts only while Umber is running, unless your
desktop has a clipboard manager, which is how X11 and Wayland work rather than
anything Umber decides.

## Documents

**Umber saves to OpenRaster** (`.ora`), the same format it reads, so anything
you make here opens in Krita, GIMP, MyPaint, Drawpile and Pinta. There is no
format of its own, deliberately.

| Opens | |
|---|---|
| `.ora` | OpenRaster: Krita, MyPaint, GIMP, Drawpile, Pinta |
| `.kra` | Krita |
| `.clip` | Clip Studio Paint |
| `.psd` | Photoshop |
| `.png` | a flat image |

| Exports | |
|---|---|
| PNG, JPEG, TIFF, GIF, BMP | flattened, with what each format will cost *this* document named before it writes |

Anything lost on the way in is named in a notice when the document opens, rather
than buried in a log: a flattened group, a dropped mask, a blend mode with no
counterpart. Formats that would import subtly wrong are refused by name instead.

The installed packages offer Umber for all five, so you can open one from your
file manager. Umber is added as a choice rather than taking the file type over,
so whatever opens your `.psd` files today still does.

On Windows and Linux the packages also draw thumbnails, so a folder of `.clip`
or `.kra` files shows the artwork instead of a row of identical page icons.

Several documents are open at once in tabs, each with its own layers, history
and view. **A saved document carries its undo history**, so one reopened
tomorrow can still be stepped back through.

## The workspace

![The settings dialog, Shortcuts pane](images/settings-shortcuts.png)

Every panel is a module you drag where you want it, the tool rail included, and
they are **locked while you paint**. **Window, Customise layout** unlocks them,
and your arrangement is saved between runs.

Six themes ship. Two are Umber's own; the other four take their greys from
Photoshop, Clip Studio Paint, Krita and MediBang Paint, so a painter arriving
from one of those starts with colours they already know. Make your own from a
copy of any of them. There is an interface scale for a dense display, which
leaves the canvas alone.

Shortcut labels follow your own keyboard, so a Nordic layout shows the key that
actually zooms. **Settings, Input & pen** is the page to open when a pen feels
wrong.

## Your work is hard to lose

- **Autosave** every five minutes, waiting for a gap between strokes so it never
  interrupts one and never pauses the canvas.
- Documents you have saved are written back. Ones you have not go to a folder of
  Umber's own, and those copies expire after a month, adjustable or off.
  **Nothing Umber deletes is ever a file you chose the place for.**
- Closing with unsaved work asks first, and **names** every document at risk.
- If Umber stops without closing properly, the next start **offers its copies
  back**, naming each document and when it was last written. Opening one puts
  the painting in front of you and writes nothing over the file it came from
  until you save it there yourself. Saying no keeps every copy where it is.
- If Umber does stop, a window opens saying so, and saying whether your work was
  written down and where. The technical details fold out, and go to a file you
  can attach to a bug report. Nothing is sent anywhere.

## Controls

| Input | Action |
|---|---|
| Left drag | Use the selected tool |
| `B` / `E` / `S` / `T` / `I` / `H` / `Z` | Brush / eraser / select / transform / eyedropper / pan / zoom |
| `P` | Path tool |
| `Ctrl` + `D` | Deselect |
| `Ctrl` + `C` / `X` / `V` | Copy / cut / paste |
| `Shift` / `Ctrl` / both + drag with Select | Add to the selection / take away / keep the overlap |
| `Enter` / `Esc` while selecting | Close / abandon the outline |
| `Enter` / `Esc` while transforming | Put the picture down / throw the move away |
| `X` | Swap foreground and background colours |
| `Alt` + drag, or the eyedropper | Take the colour under the pointer. On Windows, drag off the window to take one from anywhere on the screen |
| `Alt` + move, nothing held | Resize the brush; right and up is bigger |
| `[` / `]` | Decrease / increase brush size |
| Middle drag, or `Space` + drag | Pan |
| `Shift` + `Space` + drag | Turn the view |
| `4` / `6` / `5` | Turn the view left / right / upright |
| Wheel / `Shift` + wheel | Scroll up and down / side to side |
| `Ctrl` + wheel | Zoom at cursor |
| `Ctrl` + `+` / `-` / `0` / `1` | Zoom in / out / fit / 100% |
| `Ctrl` + `Z`, `Ctrl` + `Shift` + `Z` | Undo / redo |
| `Ctrl` + `Shift` + `H` / `V` | Flip the canvas left-to-right / top-to-bottom |
| `Ctrl` + `S`, `Ctrl` + `Shift` + `S` | Save / save as… |
| Two-finger drag (touch) | Pan, pinch to zoom, twist to turn |

Everything except the held modifiers is rebindable. On macOS `Ctrl` here is
`Cmd`, and the dialog names it that way.

**Pen pressure** works on touch screens and on Windows, where a pen arrives
through Windows Ink carrying 1024 levels. Elsewhere Umber falls back to a flat
setting or a speed-derived approximation, and a mouse always paints at full
pressure.

**If Umber is slow**, Settings, Performance has a button that measures your
device. Send us a screenshot of the table.
