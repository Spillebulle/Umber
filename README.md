<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="docs/images/banner-paper.png">
    <img src="docs/images/banner.png" alt="Umber" width="800">
  </picture>
</p>

<p align="center">A painting app built for <b>latency</b>: the shortest path from pen to pixels.</p>

![The Umber workspace: the tool rail, the canvas, and the Colour, Brushes, Layers and History modules](docs/images/window.png)

## Download

**Umber 0.1.15** · [All files and checksums](https://github.com/Spillebulle/umber/releases/latest)

| System | x86-64 | ARM64 |
|---|---|---|
| Windows | [Installer](https://github.com/Spillebulle/umber/releases/download/v0.1.15/umber-setup-0.1.15-x64.exe) | [Installer](https://github.com/Spillebulle/umber/releases/download/v0.1.15/umber-setup-0.1.15-arm64.exe) |
| macOS | [Universal `.tar.gz`](https://github.com/Spillebulle/umber/releases/download/v0.1.15/umber-0.1.15-universal-apple-darwin.tar.gz) | |
| Debian, Ubuntu, Mint | [`.deb`](https://github.com/Spillebulle/umber/releases/download/v0.1.15/umber_0.1.15_amd64.deb) | [`.deb`](https://github.com/Spillebulle/umber/releases/download/v0.1.15/umber_0.1.15_arm64.deb) |
| Fedora, openSUSE | [`.rpm`](https://github.com/Spillebulle/umber/releases/download/v0.1.15/umber-0.1.15-1.x86_64.rpm) | [`.rpm`](https://github.com/Spillebulle/umber/releases/download/v0.1.15/umber-0.1.15-1.aarch64.rpm) |
| Arch, CachyOS | [`.pkg.tar.zst`](https://github.com/Spillebulle/umber/releases/download/v0.1.15/umber-bin-0.1.15-1-x86_64.pkg.tar.zst) | |
| Any other Linux | [AppImage](https://github.com/Spillebulle/umber/releases/download/v0.1.15/Umber-0.1.15-x86_64.AppImage) | [AppImage](https://github.com/Spillebulle/umber/releases/download/v0.1.15/Umber-0.1.15-aarch64.AppImage) |
| Android | | [`.apk`](https://github.com/Spillebulle/umber/releases/download/v0.1.15/umber-0.1.15-android-arm64.apk) |

## Install

| System | Install |
|---|---|
| Windows, Linux, with [Brokey](https://github.com/Spillebulle/Brokey) | Search for Umber and choose Install |
| Ubuntu, Debian, Mint | `sudo apt install ./umber_0.1.15_amd64.deb` |
| Fedora, openSUSE | `sudo dnf install ./umber-0.1.15-1.x86_64.rpm` |
| Arch, CachyOS | `sudo pacman -U ./umber-bin-0.1.15-1-x86_64.pkg.tar.zst` |
| Any other Linux | `chmod +x Umber-0.1.15-x86_64.AppImage`, then open it |
| Windows | Open the installer |
| Android 9 and newer | Open the `.apk` on the tablet |

The packages keep Umber up to date through your system's updates; the
[Spillebulle archive](https://github.com/Spillebulle/packages) has the commands for adding it first. You need a GPU
with Vulkan, Direct3D 12 or Metal. More, and building from source, in [`docs/install.md`](docs/install.md).

## Brushes

<img src="docs/images/brushes.png" alt="The Brushes module: a searchable list of presets, each drawing its own stroke" align="right" width="300">

258 presets, grouped by what they do, each row drawing a real stroke of the real brush. Imports MyPaint, GIMP,
Krita, Photoshop and Clip Studio brushes, and makes your own; [more in the feature guide](docs/features.md#brushes).

<br clear="right">

## Brush tweaks

<img src="docs/images/tweaks.png" alt="The Brush tweaks module: six rails" align="right" width="270">

Six rails for changing the brush in your hand while a picture is under way, each with a keyboard pair. Picking a
brush puts its own saved settings back.

<br clear="right">

## Layers

<img src="docs/images/layers.png" alt="The Layers module: a folder holding two layers, a linked pair below it, and a tick box on every row" align="right" width="300">

Masks, clipping, locks, link groups and folders, with every row showing what is on that layer. Tick several rows
to show, hide, lock or delete them at once; [more in the feature guide](docs/features.md#layers).

<br clear="right">

## Print and cut

Draw cut lines with the Path tool or Trace outline, print the sheet with registration marks, and send the cuts to a
Silhouette cutter from Umber. [How it works](docs/features.md#print-and-cut).

| Family | Machines |
|---|---|
| Portrait | Portrait, Portrait 2, 3 and 4 |
| Cameo | Cameo, Cameo 2 to 5, Plus, Pro and Alpha models, Cameo Pro Mk II |
| Older | Silhouette SD, Craft Robo CC200-20 and CC300-20 |

## Colour

<img src="docs/images/picker-wheel.png" alt="The Colour module: a hue ring with a triangle inside it" align="right" width="270">

A wheel with a triangle or a square, a saturation and value square, sliders and harmonies. Palettes are GIMP `.gpl`
files, and Umber also opens `.ase`, `.aco`, `.pal` and `.hex`; [more](docs/features.md#colour).

<br clear="right">

## Text

<img src="docs/images/text.png" alt="The Text module: what you have typed, the face and its size, and a preview of the setting" align="right" width="270">

Type in any font on the machine, with kerning and ligatures, and place it with the transform tool. A text layer stays
text, so you can fix a typo after reopening the document; [more](docs/features.md#text).

<br clear="right">

## Selections

Rectangle, lasso and polygon selections with feathering, which clip every stroke. Transform moves, scales and turns
a region, and copy and paste work across tabs and with other apps; [more](docs/features.md#selections-and-moving-things).

## Documents

Umber saves to OpenRaster, so your work opens in Krita, GIMP, MyPaint and Pinta. Anything lost on import is named
when the document opens; [more](docs/features.md#documents).

| Opens | From |
|---|---|
| `.ora` | OpenRaster: Krita, MyPaint, GIMP, Drawpile, Pinta |
| `.kra` | Krita |
| `.clip` | Clip Studio Paint |
| `.psd` | Photoshop |
| `.png` | a flat image |

## Workspace

<img src="docs/images/settings-themes.png" alt="The settings dialog, Themes pane" align="right" width="300">

Every panel is a module you drag where you want it. Six themes ship, four with the greys of Photoshop, Clip Studio,
Krita and MediBang Paint; [more](docs/features.md#the-workspace).

<br clear="right">

## Autosave

Umber autosaves between strokes every five minutes and offers its copies back after a crash, naming each document.
It never deletes a file you chose the place for; [more](docs/features.md#your-work-is-hard-to-lose).

## Controls

| Input | Action |
|---|---|
| `B` / `E` / `S` / `T` / `P` | Brush / eraser / select / transform / path |
| `[` / `]` | Brush size |
| `Space` + drag, middle drag | Pan |
| `Ctrl` + wheel | Zoom at the cursor |
| `Shift` + `Space` + drag | Turn the view |
| `Ctrl` + `Z`, `Ctrl` + `Shift` + `Z` | Undo / redo |

Everything is rebindable. [Every shortcut](docs/features.md#controls).

## Credits

| What | By | Licence |
|---|---|---|
| [Archivo](https://github.com/Omnibus-Type/Archivo), the typeface | Omnibus-Type | SIL Open Font License 1.1 |
| [Lucide](https://lucide.dev), the icons | Lucide Contributors | ISC |
| [MyPaint brushes 2.0.2](https://github.com/mypaint/mypaint-brushes), 196 presets | MyPaint contributors | CC0 1.0 |
| [Krita brush bundle 2025-01](https://www.davidrevoy.com/article1060/krita-brushes-2025-01-bundle) | David Revoy | CC0 1.0 |
| [Krita brush presets v2.1](https://gitlab.com/raghukamath/krita-brush-presets) | Raghavendra Kamath | CC0 1.0 |
| [Free Krita brushes for game artists](https://github.com/GDQuest/krita-free-brushes) | GDQuest | CC BY 4.0 |

Every shipped brush keeps its author and licence; [`docs/brush-sources.md`](docs/brush-sources.md) records each one.

## Licence

GNU General Public License v3.0 or later. See [LICENSE](LICENSE).
