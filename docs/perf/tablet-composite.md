# The canvas composite on a tablet

Research, not an implementation. The report is 3 to 5 FPS on a Lenovo Tab M11
(Helio G88, Mali-G52 MC2, 1920x1200) with the default 2048x2048 one-layer blank
document. This file covers the on-screen composite only: `composite.wgsl`,
`tiles.wgsl`, `blend.wgsl` and how `canvas.rs` drives them. The frame loop, the
stroke passes and other applications are covered elsewhere.

**Nothing here was measured on the tablet.** "Measured" means an RTX 3080 on
Vulkan. "Estimated" means arithmetic. Every tablet millisecond is an estimate.

## 1. The answer

**The composite is too slow on this GPU, and it does not explain 3 to 5 FPS by
itself at the GPU's rated clock.** 3 to 5 FPS is 200 to 330 ms a frame. The
composite is estimated at 10 to 45 ms for the document as it opens. It gets to
200 ms if the GPU is held near a third of its clock at the Fit view, or if
there are four or more painted layers. Something else is taking most of the
frame, or the GPU is not running at speed.

**One test on the tablet settles this, with no new build.** Pan the document
completely off the screen. Every fragment then returns the surround colour
before any texture is read. If the interface is still at 3 to 5 FPS, the
composite is not the cause. Do this before building anything below.

## 2. What was not determined

- The real frame time split on the tablet. No timing, no trace.
- The GPU's clock while Umber runs. MediaTek publishes "up to 1 GHz" only.
- Whether the chip has two or three arithmetic units a core. Arm allows both
  for a G52. Secondary lists call MediaTek's part "2EE", and no primary source
  was found. The model below uses two. Three would make the arithmetic third
  cheaper.
- Whether the composite needs more than 32 registers. Arm halves the thread
  count above that, 768 to 384 a core. Arm's offline compiler would say, and it
  is not installed here.
- Whether the driver reports image robustness. If it does not, wgpu adds a size
  query and a clamp to every `textureLoad` (section 4).
- The tablet's display scale. It moves the Fit zoom by a few percent.

## 3. The default view is not the one the leads assumed

`app.rs` calls `fit_view` at start-up with the *whole surface* as the canvas
size, before the panels are laid out. The first frame corrects `canvas_size`
and the pivot, and does not fit again. So the opening zoom is

    min(1920, 1200) / 2048 * 0.9 = 0.527

and the zoom after pressing Fit is smaller, because the panels are then taken
off. At a display scale of 1.5 the region is about 1374x1011, which gives 0.444.

`tile_box` takes `ceil(spread) + 1` taps an axis, where `spread` is
`1/zoom - 1`, capped at 4.

| View | Zoom | Spread | Taps a layer | Document pixels shaded |
|---|---|---|---|---|
| As it opens | 0.527 | 0.90 | **4** | 1080² = 1.17 M |
| After Fit, landscape | 0.444 | 1.25 | **9** | 909² = 0.83 M |
| After Fit, portrait | about 0.29 | 2.5 | 16 | about 0.35 M |

**"Up to 16 taps at the default view" is wrong.** It is 4, and 9 after Fit.
Sixteen starts below a zoom of one third.

## 4. Work per document pixel

Texture fetches, one layer, no mask, no stroke live:

| | Opening view | Fit |
|---|---|---|
| Stroke scratch, `scratch_box` | 4 filtered | 9 filtered |
| Page table | 4 | 9 |
| Layer texels, blank layer | **0** | **0** |
| Layer texels, painted layer | 16 | 36 |
| **Total, blank** | **8** | **18** |
| **Total, painted** | **24** | **54** |

**The blank document reads no layer pixels at all.** An unbacked tile returns
before the atlas is touched. What a blank document pays for is arriving at the
address, over and over, and for a stroke texture that is known to be empty.

Arithmetic, counted by hand from the source as scalar operations. Treat it as
good to a factor of two:

| Part | Operations |
|---|---|
| One unbacked tap, with its loop step | about 70 to 85 |
| One backed tap, four loads and the lerp | about 160 to 175 |
| One stroke tap | about 15 |
| Once a pixel: transform, bounds, checker, blend, two sRGB curves (6 `pow`) | about 150 to 200 |
| **Blank, opening / Fit** | **about 490 / 915** |
| **Painted, opening / Fit** | **about 880 / 1755** |

Two costs are not visible in the WGSL. They were read in `wgpu-hal` 29.0.4
(`vulkan/adapter.rs`) and `naga` 29.0.4 (`spv/image.rs`):

- Where the driver does not report `robustImageAccess`, the policy for
  `textureLoad` is `Restrict`. Each load then also queries the mip count and
  the texture size and clamps. That would be 45 times a pixel at Fit on a
  painted layer. A `textureSampleLevel` has no such check.
- `force_loop_bounding` is on, so each loop carries a second counter.

## 5. What the GPU can do

From Arm's GPU datasheet, per core and per clock, for a Mali-G52: 2 bilinear
samples, 2 pixels, and 32 (two arithmetic units) or 48 (three) FP32
operations, where a fused multiply-add counts as two. The warp is 8 wide and
the texture cache is 16 KB. With two cores at 1 GHz that is:

- 4 G bilinear samples a second,
- 4 G pixels a second,
- 64 GFLOPS FP32 with two units a core, 96 with three. About 32 G ordinary
  scalar operations a second is a fair planning figure for two units.

**This GPU is limited by arithmetic, not by fetches.** Fit on a painted layer is
45 M fetches, about 11 ms, and 1.46 G operations, about 46 ms. Memory traffic is
small at one layer: 17 MB for the layer, 4 MB for the stroke and 9 MB for each
pass over the screen.

### Two estimates

1. The operation count above, over 32 G a second.
2. The shipped shader measured on the RTX 3080, times the ratio of peak FP32
   (29.8 TFLOPS against 64 to 96 GFLOPS, so 310 to 465). Crude, and independent
   of the hand count.

| One layer | Measured, RTX 3080 | Estimate 2 | Estimate 1 | **Planning range** |
|---|---|---|---|---|
| Opening view, blank | 0.10 ms* | 32 to 48 | 18 | **10 to 45 ms** |
| Opening view, painted | 0.127 ms | 39 to 59 | 32 | **20 to 60 ms** |
| Fit, blank | 0.14 ms* | 43 to 65 | 24 | **25 to 65 ms** |
| Fit, painted | 0.18 ms | 56 to 84 | 46 | **45 to 85 ms** |
| Each further painted layer, Fit | 0.12 ms | 37 to 56 | 36 | **35 to 55 ms** |
| Each further painted layer, opening view | 0.083 ms | 26 to 39 | 21 | **20 to 40 ms** |

\* Measured with 14% of the tiles backed, which is the nearest the harness has
to a blank layer. The truth is a little less.

The low ends allow for both instruction pipes being busy. The ranges assume
1 GHz. A clock of 500 MHz doubles them. The blank document reaches 200 ms only
if the GPU runs at about a third of its clock or slower, at Fit.

**The layer count matters more than the blank case.** Five painted layers at Fit
are about 200 to 300 ms. Fixing whatever holds the blank document at 4 FPS will
not make a real picture usable.

## 6. The variants, measured

`measure-composite` was copied to the E: drive with a patched copy of the
shaders, so nothing in the checkout changed. 2048x2048 canvas, 1920x1200 output,
`--minify`, fully painted layers, the "tiled" column. Milliseconds a pass.
The machine was busy for part of the run. The figures are from blocks with a
spread under about 15%, and runs agree within about 10% there.

| | 0.527, 1 layer | 0.445, 1 | 0.445, 8 | 0.3, 8 |
|---|---|---|---|---|
| Shipped | 0.127 | 0.18 | 1.03 | 0.94 |
| A: no stroke fetch when no stroke is live | 0.106 | 0.149 | 0.99 | 0.89 |
| B: A, plus one page-table read and hardware taps | 0.098 | 0.111 | 0.70 | 0.74 |
| C: B, plus a Normal-only blend and a constant checker | 0.085 | 0.112 to 0.123 | 0.69 to 0.71 | 0.72 to 0.78 |

- A saves about 17% at one layer.
- A and B together are **1.6x at one layer and 1.5x at eight** at Fit.
- C buys up to 15% at 0.527 and nothing that can be resolved at Fit.

By the operation count, B is nearer 4x or 5x on a painted layer. A desktop
driver hides much of the difference, and the desktop figure includes a fixed
cost per pass. The tablet should land between 1.5x and 4x. The plan uses that
range.

`hw-fast` in the existing harness is not the same thing as B. It still walks to
the address once for every tap, which is why section 11.6 of
`composite-throughput.md` priced it at 8%.

## 7. Do the desktop verdicts hold here?

| Verdict in `composite-throughput.md` | On this GPU |
|---|---|
| R6, dirty regions, is first | Holds, and is worth much more. |
| R5, a screen cache of the stack below the active layer, is below R6 | Holds. R6 covers it. A partial cache also needs `Rgba32Float`, which is 37 MB here and samples badly on Mali. |
| R7, no mip proxy *per layer* | Holds. It still loops over every layer. |
| No canvas-sized bake, because a resampled fold is not a fold of resamples | **Does not hold as a reason to refuse it here.** See 8.2. |
| The filter's 1.25x to 1.88x is affordable | Does not hold. It is most of the frame. |
| "No apron, no hardware tap", because the sampler's rounding can step over a tile edge | Holds *at* the edge. Away from it there is nothing to step over. See 8.1. |
| Arithmetic is not worth attacking | Does not hold. Arithmetic is the limit here. |
| R4, the uniform arrays | Holds. Uploading 6 KB is nothing, and the loop stops at `layer_count`. |

## 8. The options

### 8.1 Cheaper pixels

**Skip the stroke texture when no stroke is live.** Today it is read on every
frame, including at rest, because `stroke_color.a` is the brush's opacity and
not a sign that a stroke exists. It needs one flag. It is exact: zero coverage
leaves the layer as it was under every mode, and an empty scratch is zero.
*Rotation:* no effect.

**Skip draws that hold nothing.** A slot with no backed tile contributes
nothing. This is R1's rule with one more condition, and the same two traps: an
unclipped draw may go only if nothing clipped answers to it, and `active_index`
has to be worked out again from the same pass. The active layer stays while a
stroke is live. A blank document becomes zero iterations. It does nothing for a
painted one. The page table already skips unbacked tiles in a painted layer.
*Rotation:* no effect.

**Scissor to the canvas region**, and clear to the surround colour. It saves
about 1 ms at the opening view, where most of the rest is already surround. It
saves about 40% when the picture fills the window. It is exact.
*Rotation:* the region is a screen rectangle, so no effect.

**Draw the canvas inside the interface's own render pass.** Today the composite
pass stores the screen and the egui pass loads it back, which on a tiled GPU is
about 18 MB of traffic for nothing. Estimated 1 to 4 ms. The picture does not
change. *Rotation:* no effect.

**One page-table read and hardware taps (variant B).** Work out the document
rectangle the whole footprint covers. If it is inside one tile with a texel to
spare on every side, read the table once and take the same taps in the same
places with `textureSampleLevel`. Otherwise use today's code. On a 256 tile the
slow path is about 4 to 6% of pixels.

- The margin of one texel is what answers the recorded objection. The sampler
  cannot cross into the next tile if the footprint is a whole texel away.
- It is **not byte exact**. The sampler's weights are 8 bits, so expect a
  difference of about one level.
- Use it only where `spread` is above zero, which is only the screen. Exports,
  both picks and the smudge probe pass `minify: false`, so they keep today's
  code and today's bytes.
- `scratch_box` keeps its taps in the same places, so the preview and the
  committed layer go on being filtered alike.
- Zoom 1 and above on the tablet still takes four hand loads a layer. The same
  fast path could serve it, under the same `minify` gate. That changes desktop
  bytes by a level at working zoom and should be decided separately.
- *Rotation:* works, and is the reason to prefer it to a cleverer kernel. The
  taps move along the two rotated axes and the test uses the footprint's
  bounding box. Merging the taps into fewer separable ones would be cheaper
  still, and only works with no rotation.

**Constant checker colours, and the checker only where the picture is
see-through.** This removes three of the six `pow`s. It is trivial. Small gain.

**A separate pipeline for the common case** (all Normal, no masks, no clips, no
stroke). Measured at nothing to 15% on the desktop. It could be more here,
because the 23-mode switch sets the register count for every document and 32
registers is a cliff. Do it only if a compiler report or a device timing says
so. It must be generated from the same source with WGSL `override` constants,
never as a second copy.

**f16.** FP16 is twice the FP32 rate on this chip. But the address has to stay
FP32, and the address is most of the arithmetic. It also needs
`Features::SHADER_F16`, which Umber does not ask for. Last, if ever.

**Uniform layout.** No measurable gain. Leave it.

**Turning wgpu's shader checks off** for this module. It needs `unsafe`, and
variant B removes most of the loads the checks apply to. Not worth it.

### 8.2 Fewer pixels

**A kept picture of the screen (R6).** Composite into a texture Umber keeps, the
size of the window and in the surface's own format, then copy that into the
interface's pass with one load a pixel. It is 9 MB.

- *Idle frames, hovers, panel drags, marching ants:* the copy alone. Estimated
  2 to 5 ms.
- *A stroke:* the copy, plus the stack over the rectangle this frame's dabs
  reached. 150x150 pixels is 1/37 of the picture.
- *Pan, zoom, rotate:* no help. Full cost, plus the copy.
- The key is the uniform block's own bytes, every drawn slot's `slot_revision`
  (masks and effect slices included), and the atlas and page-table identity. The
  stroke's scratch has no revision. It needs one, bumped inside `draw_dabs` and
  `clear_stroke`. A missed bump is a stale picture, so it belongs inside the
  methods.
- The damage has to be this frame's dabs and not the stroke's whole `bounds`.
  Take it from the same numbers that feed `bounds` and `damage`, and grow it by
  the filter's reach.
- At pointer-up, recomposite the committed pieces and not the window. A long
  stroke is one slow frame.
- A live effect on the active layer spreads outside the dab. Fall back to a full
  composite first and narrow it later.
- It is byte exact, so `composite-throughput.md` section 9's rule can be tested
  as written. The desktop gains too.
- wgpu always sets the render area to the whole attachment
  (`vulkan/command.rs`). A small scissored pass may still load and store the
  whole texture on a tiled GPU. At worst about 18 MB, 2 to 4 ms.
- *Rotation:* the camera's matrix joins the key. The damage is the bounding box
  of the rotated rectangle, so it is up to twice the area at 45 degrees.

**A flattened picture of the document, with mips.** Composite the stack at one
document pixel to one texel, keep mips of it, and draw the screen from that with
one trilinear sample. This is the only option that makes panning, zooming and
turning independent of the layer count. Two-finger gestures are constant on a
tablet, and they are exactly what the screen cache misses.

- *Cost a frame:* one sample a pixel. Estimated 3 to 8 ms with any number of
  layers.
- *A stroke:* recomposite the damaged rectangle at document scale, then that
  rectangle in each mip.
- *Memory:* 22 MB at 2048², 89 MB at 4096², 533 MB at 10000². It needs a limit.
  Above it, keep a half or quarter size one for zoomed-out views, and use the
  direct path closer in.
- *The refusal in `composite-throughput.md` 5.4* is that this is not bit
  identical to what the screen shows now. That is true. It is also what the
  exported file looks like when it is scaled down, so neither answer is the
  wrong one. Differences show at soft edges under Colour Dodge, Colour Burn and
  Divide.
- *Pointer-up:* the preview and the commit both land at document scale and then
  go through one filter. The rule is easier to keep here than it is today.
- *Exports, picks and the smudge probe* keep their own path. None may read it.
- Store it as `Rgba8UnormSrgb`, premultiplied, background included and checker
  not. Filtering then happens in linear light.
- A single mip chain is slightly softer than the box filter. Somebody has to
  look at thin lines at 0.3 to 0.9 before this is kept.
- *Rotation:* the best of all of them. The mips need no second axis and the
  cache survives a turn.

**Draw the last frame moved, while a gesture runs.** It is cheap, leaves blank
edges, and the picture sharpens when the hand stops. The flattened picture does
the same job without that. Not proposed.

### 8.3 What rotation breaks in the shipped shader

`tile_box` is an axis-aligned box and its comment says so. Under rotation:

- `scale` becomes two vectors, and so does the footprint. `tile_box` and
  `scratch_box` have to change together, or a stroke changes at pointer-up.
- The export, the picks and the probe stay unrotated, and their bytes must not
  move. Zero spread has to remain the identity.
- The document's edge is a hard inside test. It will look like a staircase at an
  angle and needs softening.
- The checker stays in screen space, which is right.

## 9. The plan

Estimated tablet milliseconds for the composite alone, landscape, Fit, 1 GHz.
One layer, then five painted layers.

| Step | Blank | 1 painted | 5 painted | Effort |
|---|---|---|---|---|
| Today | 25 to 65 | 45 to 85 | 190 to 300 | |
| 0. Find out what the frame is | same | same | same | hours |
| 1. Exact cuts | **2 to 6** | 35 to 70 | 175 to 290 | 1 to 2 days |
| 2. One table read, hardware taps | 2 to 6 | 15 to 45 | 50 to 190 | 1 to 2 days |
| 3. Kept screen: idle and interface frames | 2 to 5 | 2 to 5 | 2 to 5 | 4 to 6 days |
| 3. Kept screen: a stroke frame, small brush | 3 to 7 | 3 to 8 | 4 to 12 | |
| 3. Kept screen: pan, zoom, turn | 4 to 11 | 17 to 50 | 52 to 195 | |
| 4. Flattened picture: pan, zoom, turn | 3 to 8 | 3 to 8 | **3 to 8** | 1 to 2 weeks |

**Step 0. Measure the tablet.** Pan the document off screen and compare. Then
press Fit and compare again. Then add five painted layers. Log the adapter name
and backend that `gpu.rs` already prints, because a fallback to another driver
would explain everything by itself. Read the GPU clock if the device allows it.
A debug build that logs CPU time, the wait for the surface, and the composite
with `TIMESTAMP_QUERY` where the adapter has it would settle the rest. Stop here
if the off-screen case is still slow.

**Step 1. The exact cuts.** The stroke flag, empty draws, the scissor, the
constant checker, and the canvas drawn in the interface's pass. Fit the view
again once the panels are known, or decide not to, because it changes the tap
count from 4 to 9. *Test:* byte comparison with the cut on and off. Include a
clipped layer over an empty one, and a stroke on a blank active layer.

**Step 2. Variant B**, with two axes from the start so that rotation does not
rewrite it. *Test:* compare with the slow path at several zooms, pans and
angles, on a canvas that is not square and not a whole number of tiles (700x500),
over a *packed* atlas. Allow one or two levels. Check the tile edges by name.
Check that export, pick and probe bytes did not move. Keep
`a_pattern_finer_than_a_screen_pixel_comes_back_as_its_average` green. Add it to
`measure-composite` as a column.

**Step 3. The kept screen.** *Test:* after every step of a scripted stroke, undo,
layer change, mask edit, flip and camera move, the kept picture equals a fresh
full composite, byte for byte. Count composite draws on an idle frame and expect
none. Mutate each revision bump and see the test fail.

**Step 4. The flattened picture.** Only if step 3 leaves gestures under 30 FPS
with the layers people really use. It will, at five layers, by these estimates.
*Test:* the same scripted comparison at document scale against `export_rgba` on
an opaque document, and preview against commit at pointer-up. Have somebody look
at thin lines while zooming and turning.

Steps 1 to 3 help the desktop or leave it alone. Step 4 should start behind a
size limit and be switched on where it was measured to help.

## 10. How to repeat the desktop figures

```sh
CARGO_TARGET_DIR=E:/android-dev/perf-a-target \
cargo run --release -p umber-render --example measure-composite -- \
    --sizes 2048x2048 --layers 1,8 --zooms 0.527,0.445,0.3 \
    --output 1920x1200 --passes 64 --samples 9 --warmup 3 --minify
```

The patched variants are in `E:\android-dev\perf-a-target\exp`. `mk.py 0` to
`mk.py 3` write the shipped shader, A, B and C. Variant B there was timed and
was not checked for picture equality.

## 11. Sources

- [Arm GPU datasheet](https://documentation-service.arm.com/static/6659a973876c8d213b7870b5):
  texels, pixels, FP32, warp width, caches, thread counts.
- [MediaTek Helio G88](https://www.mediatek.com/products/smartphones/mediatek-helio-g88):
  Mali-G52 MC2, up to 1 GHz.
- [Chips and Cheese on the Mali-G52](https://old.chipsandcheese.com/?p=36191):
  special function rate, register limit, and a measured three-unit part at
  800 MHz.
