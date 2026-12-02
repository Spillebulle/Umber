# Passes and transfers on a tablet

Research, 2 December 2026, against 0.1.14 (`d42e99a`). It covers every GPU pass,
copy and upload except the arithmetic inside the on-screen composite shader. The
target is the Lenovo Tab M11. Nothing here has been built.

Figures are marked **M** (measured), **S** (read from source or from a vendor
document) or **E** (estimated). **No figure was measured on the tablet.**

## 0. What is not known

1. **Whether Mali's driver loads and stores tiles that nothing is drawn in.**
   wgpu always asks for the whole attachment. If the driver skips untouched
   tiles, the dab and commit passes are nearly free. If it does not, they cost
   the worst case below. Arm's documents do not say. Mesa's Panfrost driver does
   skip them (§2.2), but the tablet runs Arm's own driver.
2. Whether compression (AFBC) and transaction elimination are active on the
   scratch and the swapchain with this driver.
3. The real GPU times. §6 has a bench that answers the first three points in
   about a minute.
4. How much memory Android lets Umber keep on a 4 GB tablet.

## 1. The answer in short

- **These passes do not explain 3 to 5 frames a second on an empty document.**
  Idle, they cost about 1 to 3 ms (E). The rest is the composite's own shading.
- They do become the main cost once the composite is fast, and pen-up is the
  worst of them. It waits for every queued frame.
- Two live bugs on every platform came out of reading the frame order. See §3.

### The hardware

Helio G88, Mali-G52 MC2 (Bifrost, 16x16 tiles), 4 or 8 GB LPDDR4X, 1920x1200 at
90 Hz (S, Lenovo and MediaTek). The memory bus is 2x16 bit at up to 3600 MT/s,
which is 14.4 GB/s in theory (S). The estimates assume **7 GB/s** for the GPU.
So 1 MB costs about 0.14 ms, and 10 ms is about 70 MB.

## 2. The passes

### 2.1 Table

The default document is 2048x2048 with one layer. "Best" is a driver that skips
untouched tiles. "Worst" is one that does not. All milliseconds are E.

| When | Pass or transfer | Attachment | Ops | Scissor | Bytes, worst | Best / worst |
|---|---|---|---|---|---|---|
| Every frame | composite (`canvas.rs` `composite_over`, `app.rs:5065`) | swapchain 1920x1200, 4 B | Clear, Store | none | 9.2 MB written | see the composite report |
| Every frame | egui (`app.rs:5098`) | the same view | **Load**, Store | egui's own | 18.4 MB | 1.3 / 2.6 ms |
| Every frame | uniforms, 6.3 KB, and egui's vertices | staging buffer each | copy | | small | under 0.2 ms |
| Painting | dab pass (`canvas.rs:6046`) | R8, whole canvas | Load, Store | none | 8.4 MB | 0 / 1.2 ms |
| Painting, smudge or colour dynamics | dab pass, two targets (`canvas.rs:6073`) | R8 and Rgba16Float, whole canvas | Load, Store | none | 75 MB | 0 / 11 ms |
| Painting, smudge | probe (`canvas.rs:8258`) | new 8x8 target | Clear, Store, copy to a buffer | | tiny | under 0.3 ms |
| Painting, layer with effects | effect bake (`canvas.rs:9690`) | whole canvas, 4 to 6 passes for a soft shadow | Clear, Store | none | 130 to 200 MB | 20 to 30 ms |
| Dragging a float | `render_float` (`canvas.rs:7786`) | atlas page 2048², sRGB | Load, Store, and a copy | viewport | 33.5 MB | under 1 / 5 ms |
| Pen down | `clear_stroke`, its own submit (`app.rs:774`) | R8 | Clear, Store | | 4.2 MB | 0.1 / 0.6 ms |
| Pen down and pen up, after any smudge stroke | the colour scratch as well (`canvas.rs:6780`) | Rgba16Float | Clear, Store | | 33.5 MB each | 0.2 / 4.8 ms each |
| Pen up | undo read (`app.rs:650`, `canvas.rs:10751`) | copy to a staging buffer, then **a full wait** | | | the touched cells | §4 |
| Pen up | tile clears for a fresh tile (`canvas.rs:5070`) | 256 KB buffer copy each | | | 256 KB a tile | small |
| Pen up | `commit_stroke` (`canvas.rs:6284`) | atlas page 2048², sRGB | Load, Store, one pass a page | per piece | 33.5 MB a page | under 1 / 5 ms |
| Pen up, a brush with a blend mode | `commit_blended` (`canvas.rs:6579`) | a copy **and a pass per piece per tile** | Load, Store | per piece | 33.5 MB times pieces | 1 / 48 ms at ten pieces |
| After each stroke | thumbnail bounds, then picture (`canvas.rs:8612`) | 64x64 | Clear, Store | | reads up to 16.8 MB | 5 to 10 ms |
| Every five minutes | autosave capture (`canvas.rs:10020`) | copies, 4 MB a frame, then one flattened canvas | | | 4 MB a frame | 1 to 3 ms, then a full canvas composite |

Thumbnails also force whole frames. `app.rs:5190` asks for another redraw while
one is in flight, and it makes two round trips. That is 3 to 4 extra full-screen
composites after every stroke. At today's frame time that is close to a second
of GPU work (E), and it lands on the next stroke.

### 2.2 What wgpu does on Vulkan

- **The render area is always the whole attachment** (S,
  `wgpu-hal-29.0.4/src/vulkan/command.rs:851`). There is no API to shrink it.
- **A scissor is only the dynamic scissor.** It saves fragments. It saves load
  and store only if the driver skips tiles with no geometry. Panfrost does: its
  preload is limited to touched tiles and it writes clean tiles only after a
  clear (S, `pan_desc.c`, Mesa 25.0). One exception is a compressed target whose
  block size differs from the tile size, where every tile is written.
- A missing scissor on the dab pass costs nothing, because the geometry is small
  already. Adding one there would gain nothing.
- **Barriers are wide.** A sampled texture is waited for at the vertex, fragment
  and compute stages (S, `vulkan/conv.rs:269`). So the vertex work of the next
  pass waits for the fragments of the last one. With this little geometry that
  is under 1 ms (E).
- **Submissions never overlap.** Each waits for the previous one at the top of
  the pipe (S, `vulkan/mod.rs:1294`). So every extra submit is a small gap in
  which half the GPU is idle. Pen down adds one and pen up adds two.
- Each `write_buffer` and `write_texture` makes a new staging buffer (S,
  `wgpu-core-29.0.4/src/device/queue.rs:518`).

### 2.3 Compression and transaction elimination

From Arm's GPU Best Practices guide, issue 10 (S):

| Texture | Compression | Why |
|---|---|---|
| Swapchain | possible | colour attachment only, no view formats |
| Stroke scratch, R8 | possible | no view formats, no storage use |
| Colour scratch, Rgba16Float | **no** | the format is not supported before Mali-G77 |
| **Layer atlas, sRGB** | **no** | `view_formats` (`canvas.rs:3154`) sets `MUTABLE_FORMAT`, which turns it off before Valhall, and the G52 is Bifrost |

- The atlas is what the composite reads most. Losing compression may cost 1 to
  2 ms of read bandwidth in each frame (E). The raw view is there for masks and
  for `flip.wgsl`, so removing it is a large change. Measure first.
- Transaction elimination skips writing a tile whose contents are unchanged. It
  needs the texture to stay in safe layouts. The scratch does. The atlas loses
  its signatures at every buffer-to-texture copy. The swapchain loses them on
  any image that starts as undefined, which wgpu does on first use.
- Arm says plainly not to draw an interface with a Load pass over a finished
  frame. `app.rs:5098` does that.

## 3. Two live bugs: shared uniforms in one encoder

**Every platform, not only tablets. M, on an RTX 3080 with Vulkan and on WARP.**

`probe_canvas`, the autosave's flattened preview and the screen composite all
write the same buffer, `view_uniforms`. All three are recorded in the frame's one
encoder. `Queue::write_buffer` takes effect before the whole submission, so the
last write wins, and that is always the screen's.

| Case | Alone | With the screen composite in the same encoder, as `app.rs:5040` and `5065` do |
|---|---|---|
| Smudge probe over solid green | `[0, 1, 0, 1]` | `[0.033, 0.033, 0.033, 1]`, the grey round the canvas |
| Autosave preview at (10, 10) and (1500, 1000) | red, green | `[51, 51, 51, 255]` at both |

- A smudging brush picks up the top left corner of the window rather than the
  paint under it.
- An autosaved `mergedimage.png` is a picture of the screen when the document
  captured is the one in front. The layers in the file are right.

The existing tests record each alone, so they cannot see it. The repair is a
uniform slot for each composite recorded in a frame: a small ring, or a dynamic
offset. The test records the probe, or the capture, **and** a screen composite
in one encoder. Fix this first, because other work moves these passes.

I ran the renderer's own methods in the order `app.rs` calls them. I did not run
the application.

## 4. Stalls

| Where | What it waits for | Cost |
|---|---|---|
| **Pen up**, `app.rs:650` to `canvas.rs:10880` | the last submission, so **every queued frame** | below |
| Undo and redo, `swap_patch`, about `app.rs:7479` | the same, then writes a tile at a time with a submit each | the same |
| Acquiring the swapchain image | the previous use of that image | the GPU's frame time |
| Cut, copy, save, export, eyedropper | the same wait | on request only |

**M, WARP as a slow GPU whose composite takes about 110 ms, undo read of 160 KB:**

| Frames queued ahead | 0 | 1 | 2 | 3 |
|---|---|---|---|---|
| Wait | 0.29 ms | 123 ms | 216 ms | 348 ms |

The copy itself is 0.3 ms. The wait is the queue. `gpu.rs` allows two frames in
flight. So on the tablet today a pen-up over existing paint can block for 0.4 to
0.6 s (E). With a fast composite it is still 15 to 25 ms (E). A first stroke on
blank tiles does not wait, because no tile is backed and no read is made. So an
empty document hides this.

No pipeline is created mid-session. `Shared::new` builds all of them at startup,
and there is no pipeline cache.

## 5. Memory

### 5.1 The default document

**M, Vulkan on the desktop, from wgpu's allocator report:**

| | Bytes |
|---|---|
| Atlas, 4 pages of 2048² (`INITIAL_SLOTS`, `canvas.rs:486`) | 64 MiB |
| Stroke scratch, R8 | 4 MiB |
| Dab instances, 65,536 | 2.5 MiB |
| Total in use | 72 MiB |
| **Reserved from the driver, `MemoryHints::Performance` (now)** | **256 MiB** |
| Reserved with `MemoryHints::MemoryUsage` | **80 MiB** |
| After the first smudge stroke | 32 MiB more, kept |

On a tablet this is ordinary system memory. Mali's memory types differ, so its
reserved figure may differ. The swapchain adds about 28 MB for three images (E).

On the CPU side the undo history may grow to 512 MB **per document**
(`history.rs:46`). A full 2048² stroke is 16.8 MB of it. Nothing handles
Android's low memory warning.

### 5.2 What a 4 GB tablet affords

Android and other applications usually leave 1.5 to 2 GB (E). Aim for at most
600 to 700 MB for the whole application (E).

| Limit | Desktop, unchanged | Android |
|---|---|---|
| `MemoryHints` (`gpu.rs`) | Performance | MemoryUsage |
| First atlas allocation | 4 pages | 1 page, saves 48 MiB |
| `GROWTH_DOUBLING_BUDGET_BYTES` (`canvas.rs:585`) | 256 MB | 64 MB |
| Undo default per document | 512 MB | 128 MB on 4 GB, 256 MB on 8 GB |
| Default canvas | 2048x2048 | 1920x1200. Its page is 2048x1280, 10.5 MB |
| Memory note in the canvas dialog | from 256 MB a layer | from 64 MB a layer |
| Low memory warning | none | drop the colour scratch, then trim the oldest undo entries, and say so |

Growing from one page copies the old pages into the new texture. That is a
33.5 MB copy at the second, so 5 ms, once (E).

## 6. The bench

`passbench` is headless and opens no window. It times the passes above at
several sizes, with and without `view_formats`, one pass against two for the
screen, and the undo read behind queued work. The source and the aarch64 binary
are outside the repository:

- `E:\android-dev\perf-c\scratch\src\bin\passbench.rs`
- `E:\android-dev\perf-c-target\aarch64-linux-android\release\passbench`

```sh
adb push passbench /data/local/tmp/
adb shell chmod 755 /data/local/tmp/passbench
adb shell WGPU_BACKEND=vulkan /data/local/tmp/passbench
```

It runs on the desktop and it builds for Android. It has not been run on a
device. Desktop figures from it are noise and are not quoted.

How to read it:

- **"dab" with a 64 px mark, across sizes.** Flat from 128 to 4096 means the
  driver skips untouched tiles, and §7.4 is not needed. Growing with the area
  means it does not.
- **"smudge dab"** answers the same for the uncompressed plane.
- **"commit", `view_formats` true against false** prices the lost compression on
  a flat fill, which flatters compression. Treat it as the upper bound.
- **"screen", one pass against two** is what §7.1 saves.

## 7. Design options

### 7.1 One render pass for the screen

Begin the pass with Clear, draw the composite, then draw egui into the same pass.
Both already target the surface format. It saves the reload and one store, up to
18.4 MB, and one pass boundary. **1.3 to 2.6 ms every frame (E).** Low risk,
small effort, good on every platform.

Set a scissor on the composite at the same time, to the part of the window the
opaque panels do not cover. The fullscreen triangle shades about 25 to 30% of
the screen under them today (E). That share of the composite's time is saved. The
area outside the scissor keeps the clear colour. Floating windows are over the
canvas and are not part of the cut.

### 7.2 Undo capture that does not wait

1. At pen-up, record the copy of the touched pieces into a staging buffer in the
   **same encoder, before the commit pass**. The order inside the encoder
   guarantees the copy holds the pixels before the stroke, so undo stays exact.
2. Push the history entry at once, marked pending. Its size is known from the
   pieces, so the budget works.
3. Map the buffer without blocking. Fill the patch in when it arrives, one to
   three frames later. Then run the existing check for a flat piece.
4. Undo, redo, a history jump, a save that includes history, closing, suspend
   and eviction of a pending entry settle it first. Only those may block.

Keep a small ring of staging buffers and bound the bytes in flight, at say
32 MB. Past that, wait as now. **Saves 15 to 25 ms at pen-up once frames are
fast, 400 ms or more today (E).** Medium effort. The risk is the settling rule,
so put it in one method that every reader of a patch goes through.

### 7.3 Fewer submits and clears

- Move the pen-down clear and the commit into the frame's encoder.
- `commit_stroke` already clears the scratch. Keep a dirty flag and skip the
  clear at pen-down when the scratch is clean.
- Clear the colour scratch only when the stroke wrote to it.

**0.6 ms to 10 ms a stroke (E), two submits fewer.** Low risk. The dirty flag
must be set inside `draw_dabs`, so no caller can forget it.

### 7.4 A window for the dab pass, only if the bench asks for it

wgpu cannot shrink the render area, so the only lever is a smaller attachment.
Take the box that this frame's dabs touch and round it out to 256 px. Copy it
from the scratch into a small target, draw the dabs there, and copy it back. The
scratch stays one texture, so `composite.wgsl` and `commit.wgsl` do not change
and the commit still equals the preview. The `max` blend is the same blend.

For a 24 px brush the window is at most 512x512 in most frames. The smudge pass
falls from 75 MB to about 7 MB with the copies included. **Up to 1 ms for an
ordinary brush, up to 10 ms for a smudge (E). Nothing if the driver skips.**
Above about half the canvas, use the direct path.

Storing the scratch as separate tiles would avoid the copies. It would also make
the composite and the commit rebuild their bilinear reads across tile edges,
which is where a stroke starts to jump at pen-up. Not worth it first.

The same window works for a commit: one 256 px target per touched tile.

### 7.5 Blended commits in one pass a page

Copy every piece's backdrop into one atlas texture first, then draw all pieces
in one pass. `commit_blended`'s own comment names this. **Up to 40 ms at pen-up
for a brush with a blend mode if the driver does not skip (E).** Medium effort.

### 7.6 Thumbnails

- Start one only after about 300 ms with no stroke and no drag.
- While one is in flight, poll for it without compositing a frame.
- Run the bounds pass over backed tiles only.

**Removes 3 to 4 full frames and 5 to 10 ms after every stroke (E).** Low risk.

### 7.7 A dab pipeline for plain round brushes

`dab.wgsl` samples the tip, the paper and the selection for every fragment, even
when all three are placeholders. A variant with none of them does the falloff
alone. For a 1000 px brush that is roughly 15 M samples a frame, about 8 ms, and
the variant would about halve it (E). It doubles the pipelines built at startup.
Guard it with a byte comparison against the general pipeline.

### 7.8 Effects while painting

A layer with an effect rebakes the whole canvas in each painting frame, up to
4096² (`canvas.rs:307`). On a tablet, lower that limit so the bake waits for
pen-up, as it does now on larger canvases. Baking only the damaged box plus the
blur's reach is better and is a larger job. **20 to 30 ms a painting frame on
such a layer (E).**

### 7.9 Refused

| Idea | Why not |
|---|---|
| Dabs into a screen-sized target | the commit would no longer equal the preview, and the mark would depend on the zoom |
| Compute instead of raster | needs storage usage, which turns compression off; R8 storage is not guaranteed; there is no `max` blend; Arm advises against compute after fragment work |
| Transient attachments | every canvas attachment must outlive its pass |
| Subpasses | wgpu has none. §7.1 is the equivalent |
| Patching wgpu for the render area | a fork of the graphics layer to maintain. Worth proposing upstream |
| Rgba8 for the colour scratch | smudging loses precision. A last resort |
| Wider or narrower coverage scratch | R8 is right, and compresses |

## 8. Order of work

Savings are for the Tab M11 and are **E** throughout. They assume the composite
itself has been fixed, except where "today" is written.

| # | Work | Idle | Painting | Pen up | Test |
|---|---|---|---|---|---|
| 0 | Separate uniforms for each composite in a frame (§3) | | right colours | | probe and screen composite in one encoder, and capture and screen composite in one encoder, in `gpu_pipeline.rs` |
| 1 | Run `passbench` on the tablet (§6) | | | | decides 6 and 7 |
| 2 | One screen pass, composite scissored (§7.1) | 1 to 3 ms, and 25 to 30% of the composite | the same | | render both ways and compare every byte; a pixel under a panel edge |
| 3 | Undo capture without a wait (§7.2) | | | 15 to 25 ms; 400 ms or more today | whole layer read back after undo and redo, with the patch pending and settled; time pen-up behind two queued frames on WARP |
| 4 | Quiet thumbnails (§7.6) | 3 to 4 frames a stroke | no interruption of the next stroke | 5 to 10 ms | `Thumbs` model test: nothing wanted during or just after a stroke |
| 5 | Android memory settings (§5.2) | about 220 MiB less reserved | | | allocator report; `adb shell dumpsys meminfo` |
| 6 | Dirty flags and one submit (§7.3); blended commits in one pass (§7.5) | | | 1 to 10 ms; up to 40 ms blended | two strokes, the second must not carry the first; existing blend tests |
| 7 | Dab window (§7.4), if the bench says so | | 1 ms, smudge up to 10 ms | up to 4 ms | byte equality with the direct path, including across window edges |
| 8 | Plain round dabs (§7.7) | | up to 4 ms for a very large brush | | byte equality |
| 9 | Effects bake at pen-up on tablets (§7.8) | | 20 to 30 ms with effects | | the existing live-bake tests at a lower limit |

Steps 0, 2, 3, 4 and 6 help the desktop too. Steps 5 and 9 must be Android only.
Step 7 adds copies, so choose it from what the device is, not for everybody.

Run the render suite with `UMBER_TEST_SOFTWARE=1` as well for each step. On the
tablet, check each with the same stroke on the same document, and read frame
times from the frame timer, not by eye.
