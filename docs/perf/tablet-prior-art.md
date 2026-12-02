# Fast on a weak tablet: what others do

Research only. Nothing here was run on a device. Written on 2 December 2026
against wgpu 29.0.4 and winit 0.30.13.

The case: 0.1.14 runs at 3 to 5 frames a second on a Lenovo Tab M11 (MediaTek
Helio G88, Mali-G52 MC2, 1920x1200, 90 Hz) on an empty 2048x2048 document.

Three kinds of statement are kept apart. A linked one is what the source says.
**Read in source** means read in the named code. **Inferred** means arithmetic
or reasoning of ours, and no device has confirmed it.

## 1. What is not confirmed

- The tablet's driver version, its Vulkan extensions, whether it has timestamp
  queries, and its memory heaps. No report for it was read.
  `adb shell cmd gpu vkjson` on the tablet should answer most of it.
- Whether the wgpu bounds check fault in section 6 happens on this driver, and
  what the checks cost. No published measurement of that cost on Mali was found.
- Which version of the G52 execution engine the G88 has, and the clock it can
  hold. The arithmetic below assumes the maximum.
- Touch sampling rate, front buffer support, ADPF support, and whether holding
  the tablet in landscape costs a composition pass.
- How Procreate, Clip Studio, Concepts, HiPaint, ibisPaint and Infinite Painter
  work inside. Nothing primary was found. Magma was not searched.
- Every gain below. All of them are arithmetic or inference.

**The texture work of an empty document does not explain 3 to 5 frames a
second.** It comes to roughly 4 to 9 core cycles a pixel, and the tablet is
spending 174 to 290 (section 5). Something else is costing 20 times more.
Measure before building anything large.

## 2. The five that matter most

| | Technique | Likely gain here (inferred) | Cost to us |
|---|---|---|---|
| 1 | Keep the flattened picture and redraw only dirty tiles | The canvas pass falls to one or two samples a pixel, whatever the layer count | Large. Not exact off zoom 1 |
| 2 | Remove wgpu's injected checks and slim the shader | Unknown, possibly the largest. One line to try | Small to try. `unsafe` |
| 3 | Draw only what changed, and draw nothing when nothing did | Work in a stroke follows the mark and not the screen | Medium |
| 4 | Render at a lower resolution and let the display scale it | 1280x800 is 44% of the pixels | Small. The interface blurs |
| 5 | Read every pen sample, then wet ink on the front buffer | Better stroke shape and less delay. No more frames | First half small, second half large |

Section 9 has the full table and section 10 the experiments, in order.

## 3. Canvas rotation

### What the others do

| | Gesture | Snap | Keys | Reset | Readout |
|---|---|---|---|---|---|
| Krita | Two-finger twist. Shift+Space drag | Touch: each 45°, within 2°. Discrete mode: 15° | `4` and `6`, 15° | `5` | "Rotation: N°" over the canvas |
| Drawpile | Twist, after 3° | 0 within 5°. Discrete mode: 15° | not looked at | not looked at | not looked at |
| Photoshop, iPad | Two-finger twist | 0, 90, 180, 270. Can be turned off | | Quick pinch out | not found |
| Photoshop, desktop | `R` and drag, held for a moment or chosen | Shift, 15° (third party) | | Double-click the tool, or Reset View | Angle field in the options bar |
| Procreate | Pinch and twist | none documented | | Quick pinch fits the screen | none documented |
| Clip Studio | Shift+Space drag | | `-` and `^`, step is a preference | Reset Rotation in the Navigator | Navigator slider |
| Fresco | Twist | 30, 45 or 90, chosen | | | |

Sources:

- Krita: [keys](https://docs.krita.org/en/user_manual/getting_started/navigation.html),
  [drag and key step](https://github.com/KDE/krita/blob/master/libs/ui/input/kis_rotate_canvas_action.cpp),
  [touch snapping](https://github.com/KDE/krita/blob/master/libs/ui/input/KisCanvasNavigationActionStrategy.cpp),
  [readout](https://github.com/KDE/krita/blob/master/libs/ui/canvas/kis_canvas_controller.cpp).
- Drawpile: [touchhandler.cpp](https://github.com/drawpile/Drawpile/blob/main/src/libclient/view/touchhandler.cpp).
- Photoshop on iPad: [Adobe's announcement](https://blog.adobe.com/en/publish/2020/07/27/photoshop-on-ipad-adds-refine-edge-brush-and-rotate-canvas-uk).
- Photoshop desktop: [Adobe's page](https://helpx.adobe.com/photoshop/using/tool-techniques/rotate-view-tool.html),
  which refused our fetch, so this is from search results. The Shift step is from
  [Phlearn](https://phlearn.com/tutorial/photoshop-basics-rotate-view-tool/).
- Procreate: [gestures](https://help.procreate.com/procreate/handbook/interface-gestures/gestures).
- Clip Studio: [tips](https://tips.clip-studio.com/en-us/articles/541),
  [Navigator](https://www.clip-studio.com/site/gd_en/csp/userguide/csp_userguide/580_navigator_plt/580_navigator_plt_menu.htm).
- Fresco: [grids and alignment](https://helpx.adobe.com/fresco/using/grids-alignment.html),
  from search results.

### Details worth copying

- **A dead zone before the twist starts.** Drawpile waits for 3°, and only where
  the fingers are far enough apart for an angle to mean something. Once turning
  has started it stays on until the fingers lift. Without this every pinch
  zoom tilts the page a little.
- **A snap that lets go cleanly.** Krita keeps adding up what the fingers have
  turned while the canvas is held at the snap, so a slow turn still gets out
  after 2°.
- **The readout never says "-0".** Krita shows anything within 0.05° as 0.
- **A switch to turn the twist off.** Drawpile, Photoshop on iPad and
  [Infinite Painter](https://docs.infinitestudio.art/painter/technical/settings/)
  have one.

### Defaults to suggest

- Start turning at 3°, only with the fingers well apart, then stay on.
- Hold at each 45° within 2°, with Krita's release. Widen it to 5° at 0, which
  is the angle people want back most.
- 15° a key press, and 15° steps with Shift held on a drag.
- A key and a visible control that put the angle back to 0. A quick pinch
  that fits the view also resets the angle.
- The angle shown over the canvas while turning, then gone.
- A preference that turns the twist off.

### What rotation costs on this tablet

Inferred. The sampler does not care about the angle, so a rotated canvas from a
flattened texture costs what an upright one does. Two things change:

- A cache held in **screen** space misses on every frame of a turn. One held in
  **document** space does not. This is an argument for technique 1 as tiles of
  the document.
- A dirty rectangle of the document is a turned quad on the screen. Its bounding
  box grows, up to twice the area at 45° for a square.

At 1:1 an upright canvas can be read texel for texel. A turned one is always
resampled, so it looks slightly softer. That is true of every application here.

## 4. Painting applications

### Drawpile

Read in source, at commit c1d4697 of [Drawpile](https://github.com/drawpile/Drawpile).

- The layer stack is flattened **on the CPU**, a tile at a time, by worker
  threads that take the tiles in view first
  ([renderer.c](https://github.com/drawpile/Drawpile/blob/main/src/drawdance/libengine/dpengine/renderer.c)).
- The result is one RGBA8 texture. Only dirty tiles in view are uploaded. The
  screen is one quad with one filtered sample, and one more for the checker
  ([glcanvas.cpp](https://github.com/drawpile/Drawpile/blob/main/src/desktop/view/glcanvas.cpp)).
- The shader is `mediump`, with `highp` for positions only.
- Mipmaps are optional and off by default, because they caused trouble on some
  drivers ([release notes](https://flathub.org/apps/details/net.drawpile.drawpile)).
- It added a [software renderer](https://docs.drawpile.net/devblog/2024/04/04/dev-update.html)
  because the hardware one was slow or wrong on some devices.

### Krita

Read in source, in [libs/ui/opengl](https://github.com/KDE/krita/tree/master/libs/ui/opengl).

- Brushes and flattening are on the CPU. The flattened picture is uploaded as
  bordered texture tiles with a few mip levels, changed patches only.
- With the tool outline option on, the canvas is drawn into a framebuffer that
  is kept, for the dirty rectangle only, and copied to the screen. A moving
  cursor outline then redraws no canvas.
- [Instant Preview](https://docs.krita.org/en/reference_manual/instant_preview.html)
  draws a large stroke at reduced size at once and the real one behind it.
- A [frame rate limit while painting](https://docs.krita.org/en/reference_manual/preferences/performance_settings.html)
  leaves time for the brush.
- None of this has ended its delay on Android:
  [507288](https://bugs.kde.org/show_bug.cgi?id=507288),
  [499510](https://bugs.kde.org/show_bug.cgi?id=499510).

### MyPaint and Rnote

- [MyPaint](https://github.com/mypaint/mypaint/blob/master/gui/tileddrawwidget.py)
  has CPU tiles, picks a mip level by zoom, and redraws the changed box only.
- [Rnote](https://github.com/flxzt/rnote/blob/main/crates/rnote-engine/src/store/render_comp.rs)
  keeps each stroke as an image for a little more than the view and remakes them
  in the background.

### Google's ink library

[androidx.ink](https://github.com/androidx/androidx/tree/androidx-main/ink)
puts the wet stroke on its own surface over the page, on the front buffer. It
copies only the changed region each time and hands the stroke to the page when
the pen lifts. The helper read needs API 33, and there is an older one for 29.

### The closed ones

- Infinite Painter has a
  [Low Latency Mode](https://docs.infinitestudio.art/painter/technical/settings/)
  with three settings, and says it depends on the hardware.
- Procreate says its engine is on Metal and reaches
  [120 frames a second](https://procreate.com/ipad). No detail was found.
- ibisPaint says [OpenGL](https://ibispaint.com/newFeature.jsp?lang=en) and has
  a stroke prediction setting.

### What they share

**None of the open source painting applications read here blends its layer stack
for every screen pixel of every frame.** They keep a flattened picture of the
document, update the tiles that changed, and the screen pass is one or two
samples a pixel. Umber is the odd one out. On a desktop card that is a fair
trade for exactness. On this GPU it is not.

Umber should not move the flattening to the CPU. The blend maths would then
exist twice. The same shape works with the existing composite shader drawing
into cache tiles.

## 5. The Mali-G52, and what a pixel may cost

Per core, from
[Arm's GPU datasheet](https://documentation-service.arm.com/static/620e22c90ca305732a3a5dd0):

| | |
|---|---|
| Pixels written per clock | 2 |
| Bilinear samples per clock | 2 |
| FP32 operations per clock | 32 or 48, by version |
| FP16 operations per clock | 64 or 96 |
| Texture cache, load/store cache | 16 KB each |
| Trilinear, and 32-bit float with filtering | 2 and 4 or more times the cost |
| Threads | halve when a shader uses more than 32 registers |

MC2 is two cores. MediaTek gives
[1 GHz at most](https://www.mediatek.com/products/smartphones/mediatek-helio-g88).

Inferred, for 1920x1200 (2.304 million pixels) with the GPU fully busy:

| | Core cycles a pixel | Bilinear samples a pixel | FP32 operations a pixel |
|---|---|---|---|
| 60 Hz | 14.5 | 29 | 463 or 694 |
| 90 Hz | 9.6 | 19 | 309 or 463 |

Nobody gets all of it. The interface, the dab pass and the system's own
composition share it. **Plan for about 8 samples a pixel at 60 Hz and 4 to 5 at
90 Hz, for everything we do.**

### Where Umber stands

Read in source, in `composite.wgsl` and `tiles.wgsl`. Each tap of a layer is one
page table load and four atlas loads, plus one sample of the scratch. The number
of taps is 1 at 1:1 and above, 4 just below it, and 9 below half size.

| Document | Texture operations a pixel |
|---|---|
| Empty, one layer | about 8 to 18 |
| One painted layer at 1:1 | about 6 |
| One painted layer below half size | about 54 |

The last row alone is past the 60 Hz budget. Ten layers are hopeless at any zoom.

The first row is inside it, and it is the case that was reported. At 3 to 5
frames a second the GPU has 174 to 290 core cycles for each pixel, and the
texture work needs 4 to 9. The candidates for the rest:

- checks naga adds to every texture load and array index (section 6);
- registers past 32, which halves the threads;
- two 191-entry uniform arrays indexed in a loop;
- extra full-size passes, and the wait between passes;
- the CPU: egui, uploads, or waiting on the swapchain;
- a GPU clock far below 1 GHz.

### Arm's advice that applies to us

All from the
[Arm GPU Best Practices guide, 3.4](https://documentation-service.arm.com/static/67a62b17091bfc3e0a947695)
([landing page](https://developer.arm.com/documentation/101897)), by section.

- **Bilinear costs the same as nearest** (8.4). Four `textureLoad`s therefore
  cost four samples where the sampler costs one. On the desktop we measured the
  hand-made tap at 1.7 to 1. That figure may not carry over to this GPU.
- **`highp` can halve a shader's speed** (shader chapter). WGSL has no
  `mediump`, and naga 29.0.4 writes no relaxed precision hints (read in source),
  so `f16` is the only way. It is a feature to ask the adapter for.
- **Do not index uniform arrays dynamically** (10.8). About 128 bytes of
  uniforms go into registers, and the rest is memory.
- **Robust buffer access costs measurably** (8.2).
- **A fragment pass read by a vertex or compute stage creates a bubble** (3.9).
- **Clear or discard, and load only when you need to** (7). A load reads the
  whole target back into tile memory.
- **sRGB reads, writes and blends are free** (8.7). The `pow` at the end of our
  composite could be the hardware's, in any target we own.
- **Transaction elimination** (7.10) skips writing a 16x16 block that did not
  change. It saves bandwidth and not shading, and needs the image to keep a good
  layout from one frame to the next.
- **Frame buffer compression is lost with the mutable format flag on GPUs before
  Valhall** (8.8, 8.9). The G52 is one. wgpu sets that flag for any texture with
  `view_formats` (read in source, `vulkan/device.rs:475`), and our layer atlas
  has one, for the flip and for masks. The atlas is probably uncompressed here.
- On these GPUs the compressed formats include R8, RGBA8 and RGB10A2, and not
  RGBA16F or RGBA32F. The under-cache in `composite-throughput.md` R5 is
  Rgba32Float. On this GPU that is uncompressed and 16 bytes a pixel.

## 6. wgpu and naga on Mali

### The checks we do not ask for

- wgpu decides that robust image access is missing on some Mali drivers when it
  is there, and naga then adds its own clamps. It also crashed a driver's
  compiler. [Issue 10290](https://github.com/gfx-rs/wgpu/issues/10290), fixed in
  [10291](https://github.com/gfx-rs/wgpu/pull/10291), merged in September 2026.
- The fix is under Unreleased in the
  [changelog](https://github.com/gfx-rs/wgpu/blob/trunk/CHANGELOG.md), so it is
  not in 29.0.4, 30.0.1 or 30.0.2. Read in source: `vulkan/adapter.rs:2299` in
  29.0.4 has the fault.
- Where it applies, **every `textureLoad` first asks the texture its size and
  clamps the address** (read in source, `adapter.rs:2682`). We do five a tap.
- Array index clamps are always on, whatever the driver says.
- `Device::create_shader_module_trusted` turns them off per module. It is
  `unsafe`: an index out of range is then undefined. Umber uses the plain
  function everywhere.

Vello did this and
[lost devices on Mali](https://github.com/linebender/vello/issues/1815) from one
real read out of range ([fix](https://github.com/linebender/vello/pull/1817)).
So do it only for shaders whose indices are shown to be in range. Our own notes
say the page table's out of range load answers zero, which is a valid entry.
Something may be relying on that today.

### Known faults on this family

- [PR 11133](https://github.com/gfx-rs/wgpu/pull/11133), open, runs the WebGPU
  test suite on a real Mali-G52 MC2 and works round what failed. The closest
  thing to our tablet in public. It is an older driver, r20p0.
- [Issue 10186](https://github.com/gfx-rs/wgpu/issues/10186), open: a texture
  passed as a WGSL function parameter crashes a Mali driver. Our `tile_*`
  functions pass textures that way. It evidently does not crash on this tablet.
- [PR 10840](https://github.com/gfx-rs/wgpu/pull/10840), merged and not
  released: Arm's driver leaks a little for each timeline semaphore signal, and
  the device is lost after about 4.19 million submissions. At 90 frames a second
  and two submissions a frame that is 6.5 hours. **A painting application that is
  left open can reach it.** Drawing nothing when idle puts it further off.
- [Issue 10057](https://github.com/gfx-rs/wgpu/issues/10057): one driver version
  ignored a negative viewport and drew passes upside down.

### What wgpu cannot do yet

Read in source, 29.0.4, unless linked.

- The render area is always the whole attachment. A scissor saves shading and
  not the tile load and store. Small targets save both.
- The barrier before a sampled texture names the vertex stage as well as the
  fragment one. That is the dependency Arm says makes a bubble. **Each offscreen
  pass that is then sampled may stall the GPU, so passes should be few.**
- The swapchain transform is always identity.
- No shared present mode and no incremental present.
- No input attachments or subpasses
  ([10148](https://github.com/gfx-rs/wgpu/issues/10148)), so the layer fold
  cannot stay in tile memory.

### Others' experience

- Bevy fell from about
  [20 frames a second to 1](https://github.com/bevyengine/bevy/issues/10338) on
  an Android device after an added feature, and a
  [screen-filling plane](https://github.com/bevyengine/bevy/issues/11213) is
  enough to collapse it. Its mobile bloom was cut from
  [13 and 9 taps to 4](https://github.com/bevyengine/bevy/pull/21340).
- Flutter's new renderer took about
  [1.9 times as long as Skia](https://github.com/flutter/flutter/issues/195767)
  on a Mali-G31 under GLES.

No comparison of wgpu's Vulkan and GLES backends on this GPU was found.

## 7. Pen delay

**The first problem is lost samples, not delay.** Android gathers the samples
between two frames into one event with a history. winit 0.30.13 reads the newest
and drops the rest, along with tool type and tilt (read in source,
`platform_impl/android/mod.rs:380`). At 5 frames a second a curve becomes a few
straight lines. [winit 4696](https://github.com/rust-windowing/winit/pull/4696)
adds the history and is open.

From [Android's stylus guide](https://developer.android.com/develop/ui/views/touch-and-input/stylus-input/advanced-stylus-features):

- **Front buffer rendering** is for small areas such as the wet stroke. Full
  screen updates, panning and zooming are listed as things not to do with it.
- **Unbuffered dispatch** delivers samples as they happen. Whether it reaches the
  native input queue winit reads was not confirmed.
- **Prediction** draws a little ahead of the pen. Predicted points are for the
  screen only and must be taken away again.

Support for the front buffer is
[asked of the device from API 33](https://github.com/androidx/androidx/tree/androidx-main/graphics/graphics-core),
because not every device has it. androidx also turns compression off on the
fallback path, for a fault seen on a Galaxy Tab.

For us a front buffer means a second surface owned by Java or GL, drawing a wet
stroke that matches our composite. It cannot be exact for an eraser, a blend
mode, a mask, or a layer with others above it, so it would have to be kept to
plain strokes on the top layer. Vulkan has a
[shared image extension](https://registry.khronos.org/vulkan/specs/1.3-extensions/man/html/VK_KHR_shared_presentable_image.html)
for the same purpose. wgpu does not expose it.

Prediction needs no surface. It could be a tail of temporary dabs, but our
scratch is accumulated with a `max` and cannot take them back. They would need a
small texture of their own.

## 8. The rest of the hardware

**Scaler.** Android can
[scale a smaller buffer to the window](https://android-developers.googleblog.com/2013/09/using-hardware-scaler-for-performance.html)
in the display hardware. Android's Vulkan layer sets the buffer size from the
swapchain's extent and scales to the window, so configuring the wgpu surface
smaller than the window should be enough (inferred, not tried). Pointer positions
must then be scaled by us. The whole interface blurs, so as a lasting setting it
is a last resort. Drawing only the canvas smaller, into our own target, keeps
text sharp.

**Rotation by the system.** If the panel is wired portrait and the application
draws landscape, something has to turn every frame. Where the display cannot,
the [Khronos sample](https://docs.vulkan.org/samples/latest/samples/performance/surface_rotation/README.html)
measured external memory read stalls going from about 12% to 22%, in a scene
built to show it. [GSMArena](https://www.gsmarena.com/lenovo_tab_m11-12783.php)
lists this panel as 1200x1920. **Turning the tablet to portrait and reading the
frame rate tests it in a minute**, though the number of pixels drawn is the same
only when the panels are laid out alike.

**Frame rate.** [`ANativeWindow_setFrameRate`](https://developer.android.com/media/optimize/performance/frame-rate)
asks for a rate. A steady 60 is better than a missed 90.

**Performance hints.** [ADPF](https://source.android.com/docs/core/perf/performance-hint-api)
tells the system how long a frame should take, and
[thermal headroom](https://developer.android.com/games/optimize/adpf/thermal)
says when throttling is near. Support on the G88 is unknown. Not worth doing
before the frame itself is cheap.

**Memory.** The tablet has
[4 or 8 GB](https://psref.lenovo.com/syspool/Sys/PDF/Lenovo_Tablets/Tab_M11/Tab_M11_Spec.pdf),
shared with the GPU. Native and GPU memory are not held to the Java heap's
limit, and when the system runs short it
[ends the process without a word](https://developer.android.com/games/optimize/vitals/lmk).
The same page says there is no call that warns of native memory pressure in time,
and the old trim levels are deprecated apart from two. So:

- free caches when the window goes to the background;
- read `ApplicationExitInfo` at the next start, to learn whether that is how the
  last run ended;
- size caches and the undo budget from the machine's memory. The desktop default
  of 512 MB for each document is an eighth of a 4 GB tablet.

## 9. What fits us

"Fits" means a wgpu renderer with a tiled layer atlas. Gains are inferred.

| Technique | Fits | Likely gain here | Cost and risk |
|---|---|---|---|
| Flattened document tiles | Yes. Same 256 tile, same shader drawing into them | Canvas pass to about 1 or 2 samples a pixel, at any layer count, for pan, zoom and rotation | 16 MB for 2048², about 21 with mips. Differs slightly from today off zoom 1, since resampling a blend is not blending resamples (`composite-throughput.md` 5.4). Every write to a layer must mark tiles. Needs its own proof at pointer-up |
| Screen-space cache (R5, R6) | Yes, already designed | Same while painting. None while panning, zooming or turning | Exact. Reconsider Rgba32Float on this GPU |
| Trusted shader modules | Yes | Unknown. Could be large | One line to try. `unsafe`, and needs a proof of every index |
| wgpu with fix 10291 | Yes, when released | Part of the above, with no `unsafe` | An update, or a patched dependency |
| Hardware sampler inside a tile | Yes. The seams still need loads | Four loads become one sample | A branch. Small changes in rounding against today's output |
| Own pipeline for one Normal layer, no mask | Yes | Removes the loop and the arrays in the commonest case | One more statement of the fold to hold equal |
| `f16` colour maths | If the adapter has it | Up to half the arithmetic | Two variants of the shader. Rounding has to be checked against commit |
| Dirty rectangle into a kept target | Yes | A stroke costs its own area | The target is loaded whole, since wgpu cannot limit it |
| Nothing drawn when idle | Yes | Battery and heat, so a higher clock later | Audit what asks for repaints. The marching ants are 16 a second |
| Lower canvas resolution in gestures | Yes | Half each way is a quarter of the pixels | A visible change when it sharpens |
| Smaller swapchain | Yes | 44% of the pixels at 1280x800 | Blurred interface |
| No `view_formats` on the atlas | Partly. Flip and masks need them | Less bandwidth | Another route for both |
| Pre-rotated swapchain | Not in wgpu today | Unknown | A wgpu patch |
| Pen history | Yes, by a winit patch or update | Stroke shape | Small. Maps onto the samples we already take |
| Front buffer ink | Not through wgpu | Delay only | Large. A second renderer |
| CPU flattening, as Krita and Drawpile do | No | | The blend maths would exist twice |

## 10. What to try first, on the tablet

In order. Each is cheap and rules something out.

1. **Find whether it is the GPU at all.** Time the CPU frame against the wait on
   the swapchain. Run at a surface of 960x600. If the frame rate hardly moves, it
   is not the pixels, and half of this document is beside the point.
2. **Replace the composite with a flat colour.** That gives what egui and the
   surface cost by themselves.
3. **Bounds checks off** with `create_shader_module_trusted`, for a test build.
4. **Zoom in to 1:1 and beyond.** If it is much faster there, it is the taps.
5. **Turn the tablet to portrait.**
6. `adb shell cmd gpu vkjson`, and write down the driver version, robust image
   access, `shaderFloat16` and timestamp support.
7. Arm's [offline compiler](https://developer.arm.com/community/arm-community-blogs/b/mobile-graphics-and-gaming-blog/posts/accelerating-shader-programs-with-mali-offline-compiler-7)
   takes SPIR-V and lists the G52. It gives cycles, registers and which unit is
   the limit, with no tablet. Feed it naga's output with and without the checks.

Then build technique 1, unless step 1 says otherwise.
