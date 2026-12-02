# The frame loop on a tablet

Why Umber draws 3 to 5 frames a second on a Lenovo Tab M11, looked at from
everything *around* the canvas shader: what the CPU does in a frame, how frames
are scheduled, what the display does with them, and how to find out for certain.
The composite shader itself, the stroke path and memory are other documents.

Read at `d42e99a` (0.1.14). Nothing here has been run on the tablet. Every
figure says whether it was **measured** (on the development machine, an
i7-11700K), **read** (in source, with the place) or **estimated**.

## 1. The answer in short

- **The CPU half of a frame is not what costs 250 ms.** Laying out and
  tessellating the whole interface is 1.1 ms on the desktop (measured), so
  about 6 ms on one of the tablet's fast cores and perhaps 15 ms on a slow one
  (estimated). The rest is the GPU, and the CPU sits blocked waiting for it.
- **Two to three finished frames queue behind the one being drawn.** At 250 ms
  each the mark on the glass is half to three quarters of a second behind the
  hand (estimated). Holding the app to one frame in flight removes most of that
  without making a single frame faster.
- **The canvas can be drawn at a lower resolution while something moves and the
  interface kept sharp.** That is the largest gain available outside the
  shader, because it divides whatever the shader costs.
- **The FPS readout is not a frame rate.** It counts the time the app spent
  asleep. It becomes true only after 60 frames of continuous dragging, which is
  15 seconds at 4 FPS. A reading of 4 has to be confirmed before it is believed.
- **The tablet cannot say which GPU driver it is on without a USB cable.**
  Nothing on screen names the adapter. Section 9 fixes that first.

## 2. What could not be determined

- **Which phase of the frame costs what on the tablet.** Nobody here has the
  device. "GPU bound" is an inference from the desktop figures, not a reading.
- **What the Mali-G52 driver on this tablet supports**: its Vulkan version,
  whether timestamps have valid bits, and whether `VK_EXT_image_robustness` or
  `VK_EXT_robustness2` exist. The last one decides whether section 8.1 matters.
  `adb shell cmd gpu vkjson` answers all three in one go.
- **The panel's native orientation.** It decides whether the compositor rotates
  every frame (section 6.4). `dumpsys SurfaceFlinger` answers it.
- **The display density**, and so the interface scale. 1.5 is assumed.
- **The digitiser's report rate**, for a finger and for the Lenovo pen.
- **Whether MediaTek implements performance hints** on this device.

The device, from Lenovo's own sheet: MediaTek Helio G88, two Cortex-A75 at
2.0 GHz and six Cortex-A55 at 1.8 GHz, Mali-G52 MC2, 4 or 8 GB, 1920x1200 at
90 Hz, Android 13 upgradable to 15.

The CPU scale used here is Geekbench 6 single core: public TB330FU results read
428 to 446, and a desktop of this class is about 2300, so a factor of about 5.4
for the A75. The A55 factor, 12 to 15, is a guess from core class. Real code can
differ from a benchmark by a factor of two either way.

## 3. One frame, in order

`App::render`, `crates/umber-app/src/app.rs`.

| Line | What | Cost |
|---|---|---|
| 4624-4683 | polls for updates, loading, cutter, crash snapshot, thumbnails | trivial |
| 4691 | `record_frame_time`: the gap since the last `render` **started** | trivial |
| 4711 | `take_egui_input` | trivial |
| 4712 | `run_ui(ui::draw)`: **the whole interface**, every frame | 0.70 ms desktop, measured |
| 4821 | `tessellate`, one thread | 0.43 ms desktop, measured |
| 4822 | changed egui textures | usually none |
| **4843** | **`get_current_texture`. Blocks until a swapchain image is free** | the GPU's time |
| 4923 | one command encoder | |
| 4972-4980 | pending dabs taken out of the stroke and drawn | stroke document |
| 5009 | layer effects, only where stale | |
| 5065 | composite pass, full screen triangle | **the suspect** |
| 5090 | egui vertex and index upload | about 540 KB, measured |
| 5098 | **a second render pass** on the surface with `LoadOp::Load` | see 6.5 |
| 5119, 5125 | submit, present | |
| 5135-5171 | non-blocking polls: smudge probe, thumbnail, autosave | trivial |
| 5190 | asks for the next frame while drawing | |

The desktop figures are a release build running `ui::draw` headless at
1920x1200 with a moving touch of four samples a frame, 500 frames, the shipped
panel arrangement and an interface scale of 1.5. Medians; the 95th percentiles
were 2.5 ms and 0.8 ms. 250 shapes, 34 meshes, 15,188 vertices, 62,232 indices.

Two blocking calls exist on this path and no others. `get_current_texture` is
one. The eyedropper's `pick_this_frame` is the other, and only while picking.

### 3.1 Input is read before the wait and shown after it

The touch events are drained by winit, then the frame begins, then line 4843
blocks for as long as the GPU is behind. Nothing that arrives during that wait
is in the frame that follows it, because winit drains input only between
frames. The dabs drawn at line 4972 are therefore already as old as the wait.
At 4 FPS that is up to 250 ms added for nothing.

Moving the acquire to the top of the frame does not help by itself, since it
would still be inside one `RedrawRequested`. The wait has to happen *outside*
the frame, in the event loop. That is section 6.1.

## 4. The event path

**Redraws are not per event.** Every touch calls `request_redraw` (app.rs:6890),
but winit's Android backend only sets a flag, drains every queued input event,
and then delivers at most one `RedrawRequested`
(`winit-0.30.13/src/platform_impl/android/mod.rs`, `single_iteration`). A fast
digitiser cannot cause a storm of frames.

**Per event work is small.** egui-winit, a hit test, one sample in the input
log, gesture resolution, `stroke.extend` (app.rs:6707-6892). Estimated tens of
microseconds on an A75.

**Historical samples are dropped, and this one costs stroke quality at any frame
rate.** Android batches pointer moves to the display's refresh and delivers one
`MotionEvent` carrying the newest position plus the others as *history*. winit
reads `pointer.x()`, `y()` and `pressure()` and never reads the history; there
is no occurrence of the word in its Android backend. `android-activity` 0.6.1
does expose it (`Pointer::history()`).

What that means at 4 FPS, read from the Android 13 sources: the batching runs on
Java's thread (`ViewRootImpl.java:8985`), which is not blocked by Rust, so
events go on queueing at about one per display refresh, 90 a second. A slow
frame rate therefore does *not* turn a stroke into a polygon with four corners a
second. It makes the stroke late, and it loses every sample between refreshes.
A pen at 240 Hz would lose five of every eight.

**The fix is one line of Java.** In `UmberActivity.onCreate`, guarded on
`Build.VERSION.SDK_INT >= 30`:

```java
getWindow().getDecorView().requestUnbufferedDispatch(InputDevice.SOURCE_CLASS_POINTER);
```

`ViewRootImpl.java:10688` reads that setting from the window's root view, and
each sample then arrives as an event of its own, which winit already handles.
Nothing has been run, so it needs a check on the device that events go up.
The alternative is a patched winit that walks the history.

**The time on a sample is when Rust read it, not when the finger was there.**
`Editor::sample` stamps `self.now()` (editor.rs:1656), because winit's `Touch`
has no timestamp. Twenty samples drained after a 250 ms frame all get nearly the
same time. So anything driven by speed reads a burst of enormous speeds followed
by a gap: simulated pressure, and every brush with a speed input. This is a real
fault of slow frames and not merely lateness. Repairing it properly needs the
event time through winit. A cheap approximation is to spread a drained burst
evenly over the interval since the last drain.

winit also passes on no tool type, so no palm can be told from a pen, and no
hover or tilt.

## 5. The FPS readout

`average_fps` (editor.rs:4134) is `n / sum` over the last 60 intervals between
the *starts* of `render`. The loop sleeps under `ControlFlow::Wait`, so the
intervals include sleep.

| What happens | What it reads |
|---|---|
| Nothing for a minute | frozen at whatever the last frame drew |
| One 10 s pause among 59 frames at 60 FPS | 5.5 |
| A tap every quarter of a second, each frame taking 5 ms | about 4 to 8 |
| A continuous drag | the true rate, after 60 frames |

A perfectly fast tablet poked at slowly can read 3 to 5. The report of 3 to 5
FPS should therefore be asked about once: **was that during a long drag?** The
tablet is probably truly slow, since lag is visible and the arithmetic of the
composite supports it, but the number alone does not prove it.

With the shipped panels the app does go idle: a headless run with no input asks
for no further frame after the second one (measured). With the Text panel open
it asks for one every 150 ms only while it is scanning fonts, and on Android
there are no folders to scan, so that ends at once.

**Change it** to time the work: from the start of `render` to the moment the GPU
finished that frame, and count only intervals where another frame was already
wanted. Small, and it makes every later report from a tablet mean something.

## 6. Scheduling, the swapchain and resolution

### 6.1 One frame in flight

`surface_config` asks for `desired_maximum_frame_latency: 2` (gpu.rs:221).
Setting it to 1 **does nothing on Android 13**: wgpu clamps it to
`min_image_count - 1` and the platform reports a minimum of 3
(`wgpu-hal-29.0.4/src/vulkan/swapchain/native.rs:143`, AOSP `swapchain.cpp:685`).
So two frames can be queued while a third is being recorded. On a desktop where a
frame takes 5 ms nobody sees that. At 250 ms it is the difference between a
quarter of a second of lag and three quarters.

The fix is in the app:

1. After `submit`, remember the submission and mark the app *busy*.
2. A small thread waits for that submission and sends an `EventLoopProxy` wake,
   the arrangement the update check already uses. wgpu's
   `on_submitted_work_done` needs somebody polling, which is why a thread.
3. `RedrawRequested` while busy draws nothing and leaves a note that a frame is
   wanted. Touches go on being drained and go on extending the stroke.
4. The wake clears *busy* and requests the frame, which now contains every
   sample up to that instant, and whose acquire no longer blocks for long.

The cost is that CPU and GPU work no longer overlap: roughly 6 to 15 ms of CPU
against a GPU frame of hundreds of milliseconds. Once frames are near 11 ms that
trade reverses, so the rule should be "one in flight where the last frame took
longer than about two refreshes", which also leaves the desktop exactly as it
is. Keep the decision in a pure function, as `swapchain.rs` already does.

One trap: while a thread waits inside `Device::poll`, wgpu may hold a lock that
`submit` wants. With one frame in flight nothing submits meanwhile, except the
blocking readbacks at pointer-up. Test that pairing before trusting it.

Gain: latency down by one to two whole frames (estimated). Frame rate unchanged.
Effort: medium. Risk: low on the desktop if gated, medium on Android.

### 6.2 A lower resolution for the canvas, full for the interface

Render the composite into an offscreen texture of, say, half the screen in each
direction, then draw it to the surface with one bilinear tap and draw egui over
it at full resolution. A quarter of the pixels run the expensive shader.

- **Only while something moves.** When the pointer lifts and no pan or zoom is
  live, draw one frame at full resolution. Standing artwork is always exact.
- **During a stroke the canvas is soft**, the wet stroke included. At 11 inches
  and 206 pixels an inch, two thirds (2.25 times fewer pixels) is likely to pass
  unnoticed and a half is likely to be seen. Choose by measured frame time
  rather than by device: start at full, step down when a frame passes two
  refreshes, and step back up only at rest.
- **It leaves the shader alone.** The camera already reaches it as a scale, an
  offset and a pivot, all in target pixels. Scale `zoom` and `pivot` by the same
  factor and the same pass draws a smaller picture. The wider footprint does
  make `minify` use its taps at a higher zoom than before, so check the filter
  does not eat part of the gain.
- **The jump from soft to sharp at pointer-up** is the risk to look at. This
  project treats a visible change at pointer-up as a bug. Keep the low
  resolution frame for a moment and sharpen the whole canvas in one step, so it
  reads as focus rather than as the stroke moving.
- On the desktop the factor never leaves 1 and the offscreen pass must not exist
  at all, or it costs a copy of a 4K surface.

Gain: the composite's cost divided by up to 4 (arithmetic), so 4 FPS becomes
about 14 if the composite is nearly all of it (estimated). It stacks with
whatever the shader work saves. Effort: medium, about the size of one pass and
its resize handling.

**A better version is to composite once and reuse.** If the canvas lived in its
own texture, then a frame in which only the interface changed would redraw
nothing of it, and a stroke would recomposite only the rectangle its new dabs
touched. That turns a full screen pass into a few hundred pixels square for an
ordinary brush. `CLAUDE.md` already calls the missing composite cache the thing
to reconsider for the marching ants. It makes pen strokes cheap and leaves pan
and zoom, which is exactly where the lower resolution takes over. The two need
the same offscreen target, so build the target once.

### 6.3 Scaling the whole surface in hardware

Android scales any buffer smaller than its window while compositing, normally in
the display hardware. `ANativeWindow_setBuffersGeometry` is documented as doing
this, and Vulkan reaches the same thing through the swapchain's extent: AOSP's
`vkCreateSwapchainKHR` sets the buffer size from `imageExtent` and the scaling
mode to "scale to window" (`swapchain.cpp:1238, 1265`). wgpu does not compare the
configured size with the window's; it checks only the device's texture limit and
zero (`wgpu-core-29.0.4/src/device/resource.rs`, `configure_surface`). So
configuring the surface at 1280x800 on a 1920x1200 window should work **with no
change to wgpu or winit**.

It softens the interface too, text included. Changing it during a stroke
rebuilds the swapchain, so it cannot follow movement. Touch positions, `ppp` and
the egui screen descriptor all need the factor (app.rs:6489, 7005 and
`restore_surface`).

Worth having as a **measurement switch** and as a blunt emergency setting. Not
the design to ship, because 6.2 gives the same saving with sharp text.

### 6.4 Rotation

Umber asks for landscape. If the panel is natively portrait, the system rotates
every frame, either in the display hardware or with a GPU pass of its own. The
app may avoid it by drawing rotated, called pre-rotation. wgpu always declares
"not rotated" and hides the hint that says otherwise on Android, so it cannot
be done without patching `wgpu-hal`.

Google measured 1 to 3 ms frame hits on a Pixel 4 XL. Against 250 ms that is
nothing. Look at it again when frames are under 16 ms. Check once with
`dumpsys SurfaceFlinger` whether Umber's layer is composited as `DEVICE` or as
`CLIENT`; `CLIENT` means a full screen GPU pass on every frame.

### 6.5 Two passes over the surface

The composite pass stores the whole surface and the egui pass then loads it
back. On a tile based GPU that is a write and a read of 9.2 MB that would not
happen inside one pass. At the bandwidth of this memory that is on the order of
1 to 3 ms (estimated).

egui's `Renderer::render` takes a pass, so the composite can be drawn into the
same pass just before it. The vertex upload has to move above the pass, and
`composite_over`'s pass has to be given rather than made. `composite` is also
used by the export and the probes, which keep their own pass. Small, low risk,
and right for desktops as well.

### 6.6 The canvas under the panels

`composite_over` draws a full screen triangle with no scissor. With the shipped
panels at scale 1.5 the canvas region is 54% of the screen (measured), so 46% of
the pixels are painted over by panels.

At fit-to-window that is nearly free: the document is inside the region and
everything outside it returns the surround colour at once
(`composite.wgsl:241`). **Zoomed in, the document runs under the panels and the
full cost is paid for pixels nobody sees.** A scissor to the canvas rectangle
fixes it: up to 46% of the composite when zoomed in, nothing at fit. The
rectangle is already known (`canvas_rect`, app.rs:4715). Floating panels are
ignored, correctly. One line and a clear colour equal to the surround. Trivial,
low risk, and it helps desktops too.

### 6.7 Present mode, Swappy, Choreographer, frame rate hints

None of these make a slow frame faster.

- `AutoVsync` is right. Mailbox would not shorten a queue that is full because
  the GPU is slow.
- Swappy's useful idea, waiting on the previous frame's fence rather than
  letting frames stack, is 6.1. The library itself wants to own the present
  call, which wgpu makes. Not reachable without a patch.
- Choreographer ticks matter once frames are shorter than a refresh.
- `ANativeWindow_setFrameRate` (API 30) is a vote for a display rate. Once the
  app holds 45 FPS, asking for 45 or 90 stops uneven pacing. Later.

### 6.8 Drawing straight to the display

Android's low latency route is a front buffer: `androidx.graphics` draws the
newest bit of the stroke directly into the buffer being scanned out, in a small
layer over the app. It wants its own surface view and its own rendering, and
Google's own page says it is for small areas and not for full screen updates.
Umber's window belongs to `NativeActivity` and its pixels to wgpu, so this is a
second renderer for the stroke, with a second copy of the blend rules.
`CLAUDE.md` says why a second copy is refused.

Motion prediction (`androidx.input`) is smaller: it is fed Java `MotionEvent`s
and returns a guess. It would need to see the events winit takes, and a few
points of a guessed stroke drawn and never committed. It hides perhaps one
refresh of lag. Neither is worth starting while a frame takes 250 ms.

## 7. Redrawing egui less

The interface costs about 6 to 15 ms of tablet CPU per frame (estimated) and
covers about 0.55 of the screen in triangles (measured), at one texture read and
a little arithmetic each. While the composite costs hundreds, saving all of it
would not be felt. **Once the composite is fixed this becomes the largest thing
left**: 11 ms is the whole budget at 90 Hz. In order of value:

1. **Reuse the last mesh while a stroke is live.** Skip `run_ui`, `tessellate`
   and `update_buffers`, and call the renderer's `render` with the previous
   `paint_jobs`; its buffers still hold them. Run the interface properly about
   ten times a second, and always on the first and last frame of a stroke. The
   events queue safely in `egui_state` meanwhile. What has to be excluded: the
   pen dot, the marching ants, the brush ring and the scroll bars, all drawn by
   egui over the canvas. A live selection can simply switch the saving off.
   Removes nearly all CPU cost of a stroke frame. Medium effort, medium risk:
   `canvas_pivot` comes out of `run_ui`, and must not move while frozen.
2. **Keep the interface in its own texture** and draw it as one quad. Saves the
   vertices as well, costs a 9 MB texture and a blended full screen pass, so on
   this GPU it may well be a loss. Not without the measurement.
3. **A second surface for the interface**, so the system composes it. NativeActivity
   takes the whole window, and wgpu cannot target a hardware buffer layer
   directly. High effort. Not now.

**Switch dithering off on Android.** `RendererOptions::default()` at app.rs:7055
has `dithering: true`, which runs extra arithmetic on every interface pixel to
hide banding in gradients. Changing the flag is one line. Small gain (estimated
well under a millisecond) and free.

Tessellating on several threads (`epaint`'s `rayon` feature) would trade 2 ms for
waking the slow cores. No.

## 8. Other things that could be quietly slow

### 8.1 Bounds checks in the shader

wgpu compiles every shader with run time checks (`wgpu-29.0.4/src/api/device.rs:142`).
On Vulkan the image load check is left out only where the driver offers image
robustness, and loops always get an extra counter
(`wgpu-hal-29.0.4/src/vulkan/adapter.rs`, near 2682). **On a Mali driver without
that extension every `textureLoad` is preceded by a size query and a clamp.** The
composite makes many: a page table read and four texel reads per tap, up to 16
taps, per layer, so this could be a large multiplier on the tablet that no
desktop shows. Whether it applies is one line of `vkjson`.

`unsafe Device::create_shader_module_trusted` with the checks off is the
alternative for the composite module alone (canvas.rs:3799). It is sound only if
every load is in range. `CLAUDE.md` records that an out of range page table read
has happened and returned zero, so the shader must be audited or clamped by hand
in the cheap places first. **Measure before
doing it**: it is an A/B switch in section 9.

### 8.2 Validation

A release build sets no validation layers and no trace. The one flag left on is
`VALIDATION_INDIRECT_CALL` (`wgpu-types-29.0.4/src/instance.rs:258`), and Umber
makes no indirect draws (checked: no match in `umber-render/src`). Clearing it
saves building some pipelines at start and nothing per frame.

### 8.3 Software or GLES fallback

Unlikely. The manifest requires Vulkan and `force_fallback_adapter` is false.
But wgpu's GLES backend is compiled in and would be taken if Vulkan failed, and
nobody could see it: the name goes only to the log (`gpu.rs`, `with_adapter`) and
to crash reports. **Show the adapter, backend and driver in About.** It is the
cheapest item in this document and every report from a tablet needs it.

### 8.4 Logging

`android_logger` at Info. No `info!` on the per frame or per touch path. Not a
cause.

### 8.5 Start up

No pipeline cache is used, so every pipeline is compiled on every start. Slow
start, not slow frames.

### 8.6 Build flags

`opt-level = 3`, thin LTO, one codegen unit. NEON is part of the aarch64
baseline. Fat LTO would be a few percent of the CPU half at most (estimated).
`target-cpu` for an A75 would crash on an older tablet. **Do not set
`panic = "abort"`**: the app detects a dead worker thread by its unwinding.

### 8.7 Hints to the system

- **Performance hints** (`APerformanceHint`, API 33 in C, API 31 in Java) tell
  the scheduler how long a frame took against its target, so it raises the CPU
  clock. The session covers CPU threads. It may do nothing on this device, and a
  GPU bound app gains nothing either way. Try after 7.1.
- **Sustained performance mode** lowers the peak to avoid throttling. Wrong
  direction.
- **Game category** in the manifest opens Game Mode, where a manufacturer may
  downscale the app or force a driver. Umber is not a game. No.
- **Pinning to the two A75 cores** (`sched_setaffinity`) would take the CPU half
  from perhaps 15 ms to 6. It also fights the scheduler, and Android may move the
  app between core sets. First read which core the thread is on (section 9).

## 9. The measurement build

The purpose is one run on the artist's tablet, with no computer, that says where
the 250 ms goes. Everything else in this document can be ranked from the result.

### 9.1 Where it is

Settings, "Input & pen" already exists for the same reason: nobody here has the
hardware. Add a **Performance** section beside it, in the ordinary release. A
special build somebody has to install by hand will be run once and lose the
artist's settings if it is signed differently.

Two parts: an overlay switch, and a button called "Measure this tablet".

### 9.2 What is recorded

A fixed ring of 256 frames, written with `Instant` marks in `render`, no
allocation, in a model with no drawing in it like `inputlog.rs`. Observation
only: nothing may read it to decide anything.

Per frame:

- the reason it was drawn (touch, egui asked, stroke live, thumbnail, wake)
- milliseconds in each of: polls, `run_ui`, tessellate, texture upload,
  **acquire**, encoding dabs, encoding the composite, egui buffers, submit,
  present, after present
- **submit to GPU finished**, from a waiting thread
- touch events and dabs in the frame, and the age of the oldest and newest
  sample when the frame was presented
- submissions not yet finished when the frame began
- the CPU core it ran on (`sched_getcpu`)

Once per run:

- adapter name, backend, driver and driver version, Vulkan version, features
  and limits that matter (timestamps, storage, largest texture)
- surface size, window size, format, present modes offered and chosen, interface
  scale, refresh rate, rotation, Android version and device model
- Umber's version, document size, layers, zoom

### 9.3 GPU time

`TIMESTAMP_QUERY` is offered by wgpu wherever the queue reports valid bits
(`wgpu-hal`, adapter.rs:707), and Umber would request it only if present. Do not
trust it alone. Chrome's WebGPU has had timestamps from render passes on Android
come back as zero or nonsense, and found them better when written outside
passes; Unity records Mali devices where GPU time reads zero. On a tiling GPU
vertex and pixel work of neighbouring passes overlap, so a pass has no clean
beginning. Show pass times as a hint and mark them so.

What works on every driver: **one frame in flight and the time from submit to
finished.** Then take parts away and subtract. So the parts must be switchable:

| Switch | What it isolates |
|---|---|
| A. as shipped | the baseline |
| B. composite skipped, clear only | everything but the canvas |
| C. egui pass skipped | the interface's GPU cost |
| D. interface mesh frozen | the interface's CPU cost |
| E. canvas at 2/3 and at 1/2 resolution | whether cost follows pixels |
| F. filter off (`minify: false`) | the zoomed out taps |
| G. composite and egui in one pass | the store and load |
| H. composite without run time checks | section 8.1 |
| I. scissored to the canvas | section 6.6 |
| J. surface at 2/3 | the system's own scaling |
| K. empty present, nothing drawn | the floor: display, compositor, rotation |

A, B, C, E, F, I and K are a few lines each. D, G, H and J can come second.

### 9.4 The run

"Measure this tablet" opens a scratch document of 2048x2048, so the artist's work
is not touched, and for each switch draws frames continuously for two seconds
after a half second of warming up. It moves the camera along a fixed path, and
feeds a fixed synthetic stroke through the real stroke builder in a second pass.
At 4 FPS two seconds is eight frames, which is enough for a median. About a
minute in all, with a progress line and a Cancel.

Running continuously is the point. It takes out the sleep that makes today's
figure meaningless, and it repeats exactly between two builds.

Then ask for one thing only a hand can give: "draw for five seconds". That
records the real events per second, the sample ages and the dropped history.

### 9.5 Getting it out

A page of plain text, about 60 lines: the once-per-run facts, one line per switch
with median and 95th percentile of each phase, and the hand-drawn section.

- **Copy** to the clipboard. `Context::copy_text` exists; check that egui-winit's
  clipboard works on Android before drawing the button.
- **Share**, through `ACTION_SEND` with `text/plain`: a new `UmberActivity`
  method `shareText(String)`, called through `android::ask` like `openUrl`. Add
  it to `packaging/android/check.sh`, which holds the two languages together.
  The artist picks mail or chat. This is the route to build.
- **Save as a file**, through the existing save dialog and `filedialog::deliver`.
  Already works. Good fallback.

The text must hold no file names and no document names.

The overlay is the last frame's phases as four short lines in the corner, updated
four times a second, so the overlay does not become the cost.

### 9.6 The same over USB

With developer options and USB debugging on:

```sh
# Which GPU and driver Umber took
adb logcat -d | grep "GPU:"

# Everything Vulkan on this device: version, timestampValidBits,
# VK_EXT_image_robustness, VK_EXT_robustness2
adb shell cmd gpu vkjson > vkjson.txt

# Screen size, density, native orientation, refresh rates
adb shell wm size; adb shell wm density
adb shell dumpsys display | grep -iE "mode|rotation|density"

# Is Umber's layer DEVICE or CLIENT, and is it being rotated or scaled?
adb shell dumpsys SurfaceFlinger > sf.txt

# Clocks while drawing. Paths vary by kernel
adb shell cat /sys/devices/system/cpu/cpu*/cpufreq/scaling_cur_freq

# Digitiser rate: draw, then read the timestamps
adb shell getevent -lt
```

A trace of ten seconds of drawing, opened at ui.perfetto.dev:

```sh
adb shell perfetto -o /data/misc/perfetto-traces/umber.pftrace -t 10s -b 64mb \
    sched freq idle gfx view input am wm hal
adb pull /data/misc/perfetto-traces/umber.pftrace
```

What to look for: the Umber thread asleep inside the acquire for most of each
frame means GPU bound. Running means it is not, and section 7 moves to the top.
The same trace shows the core it ran on, the clocks, and how many buffers were
queued.

`simpleperf` gives CPU functions, but needs a build marked profileable.
`dumpsys gfxinfo` watches Android's own view renderer and sees nothing of
Umber. Arm's Performance Studio (Streamline) reads Mali counters, which split
"too much arithmetic" from "too many texture reads" from "too much bandwidth",
and is the tool for the composite. It needs a debuggable build. Android GPU Inspector
supports a list of devices; whether this tablet is on it was not checked.

## 10. What to do, in order

Gain is for this tablet, at today's speed. All estimated.

| # | Change | Gain | Effort | Risk |
|---|---|---|---|---|
| 1 | Adapter name in About, honest frame time, the measuring run (9) | none by itself; ranks the rest | medium | low |
| 2 | Canvas in its own texture at reduced resolution while moving, then recomposite only what changed (6.2) | 2 to 4 times on the composite; far more for strokes once only damage is redrawn | medium to high | medium: softness, a jump at rest |
| 3 | One frame in flight when frames are slow (6.1) | 250 to 500 ms less lag, same frame rate | medium | low to medium |
| 4 | Shader without run time checks, if the driver lacks image robustness (8.1) | unknown, possibly large | small plus an audit | medium: undefined reads |
| 5 | Scissor the composite to the canvas (6.6) | up to 46% of the composite zoomed in, none at fit | trivial | low |
| 6 | Unbuffered touch, so no samples are lost (4) | better strokes, no speed | one line | low |
| 7 | One pass for canvas and interface (6.5) | 1 to 3 ms | small | low |
| 8 | Frozen interface during a stroke (7) | 6 to 15 ms, worth it only after 2 | medium | medium |
| 9 | Dithering off, indirect validation off | under 1 ms, quicker start | trivial | none |
| 10 | Performance hints, frame rate vote, pre-rotation | a few ms | small to high | low |

None of 2, 3 or 8 should be active on a desktop that is keeping up. 5 and 7
help it.

## 11. Sources

- Lenovo Tab M11 specification: <https://psref.lenovo.com/syspool/Sys/PDF/Lenovo_Tablets/Tab_M11/Tab_M11_Spec.html>
- Geekbench 6 results for the TB330FU: <https://browser.geekbench.com/v6/cpu/15667161>, <https://browser.geekbench.com/v6/cpu/15636729>
- Buffer scaling, frame rate votes: <https://developer.android.com/ndk/reference/group/a-native-window>
- Pre-rotation and its cost: <https://developer.android.com/games/optimize/vulkan-prerotation>
- Frame pacing and buffer stuffing: <https://developer.android.com/games/sdk/frame-pacing>
- Performance hints: <https://developer.android.com/ndk/reference/group/a-performance-hint>
- Front buffer, prediction, unbuffered dispatch: <https://developer.android.com/develop/ui/views/touch-and-input/stylus-input/advanced-stylus-features>
- Timestamps on Android in Dawn: <https://dawn.googlesource.com/dawn/+/14aabfca88e5956630dc96ce06ef0c8eefd4afe5>
- GPU time reading zero on some Mali devices in Unity: <https://issuetracker.unity3d.com/issues/android-vulkan-getgputimerfrequency-and-gpuframetime-return-0-when-building-on-some-devices-with-mali-gpu>
- AOSP `android13-release`: `frameworks/native/vulkan/libvulkan/swapchain.cpp`,
  `frameworks/base/core/java/android/view/ViewRootImpl.java`, `View.java`,
  `android/app/NativeActivity.java`
- Crates: wgpu, wgpu-core, wgpu-hal and wgpu-types 29.0.4, winit 0.30.13,
  android-activity 0.6.1, egui and egui-wgpu 0.35.0

The API levels given for performance hints are from memory. The interface
benchmark was scratch code and is not in the repository: it runs `ui::draw` and
`Context::tessellate` in a loop with `dock::Layout::default()`. The layout has to
be set by hand, because `Editor::default` reads the arrangement saved on the
machine it runs on, which gave different figures the first time.
