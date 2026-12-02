# Making Umber fast on a tablet

Four pieces of research, done together in December 2026 after the first Android
release ran at 3 to 5 frames a second on a Lenovo Tab M11 (Mali-G52 MC2) with an
empty 2048 square document:

| Document | What it covers |
|---|---|
| `tablet-composite.md` | The shader that draws the canvas |
| `tablet-frame-loop.md` | The processor, egui, presentation, and how to measure |
| `tablet-passes.md` | Every other GPU pass, stalls and memory |
| `tablet-prior-art.md` | What other painting applications do |

Nothing in them was measured on a tablet. Every figure in those four is an
estimate. What the tablet itself said came afterwards and is at the end.

**The estimates do not add up to what was seen.** An empty canvas should take 10
to 65 ms a frame, the interface 6 to 15 ms and the other passes 1 to 3 ms, where
the tablet takes 200 to 330 ms. So the order below starts with measuring.

1. **Measure on the device.** A run in Settings that switches one thing off at a
   time. `tablet-frame-loop.md` has the design.
2. **One uniform buffer for each composite.** A fault rather than a speed-up: the
   smudge probe and the autosave's preview were read through the screen's camera,
   because every composite in an encoder wrote the same buffer and the last won.
3. **Exact cuts.** No read of the stroke texture with no stroke live, no work for
   an empty layer, the canvas drawn only where the canvas is, and one render pass
   shared with egui.
4. **Bounds checks.** wgpu adds a size query and a clamp to each `textureLoad`
   where it believes the driver lacks robust image access, and can be wrong about
   that on Mali. Only if the measurement shows it.
5. **Cheaper taps** through the hardware filter, inside a tile.
6. **A kept screen picture**, recomposited only where something changed.
7. **Pen-up without waiting**, thumbnails only when quiet, one frame in flight.
8. **Memory that suits 4 GB.**
9. **A flattened document with mips**, only if gestures are still slow after 6.

## What the tablet said

Settings, Performance on the Tab M11, 1920x1200, a new 2048 square document with
one empty layer, seen to fit. This is 0.1.14 with the measuring page and none of
the speed work. One run.

| Drawn | Frames a second | GPU ms |
|---|---|---|
| As it is | 6.0 | 167 |
| Without the canvas | 90 | 11 |
| Without the interface | 6.2 | |
| Without either | 90 | |
| Canvas at 100% | 3.3 | 305 |
| Canvas out of view | 90 | |
| Canvas without shader checks | 7.9 | 125 |

The composite shader is all of it, at about 130 ns a pixel of canvas, and it is no
cheaper at 100% where the averaging filter does nothing. The estimates above were
out by five to ten times there and about right everywhere else. Why one empty
layer costs so much is not known. The likely reason is the size of the shader,
which holds all twenty-three blend modes whether or not a document uses one.

wgpu's checks (step 4) are a quarter of it, so leaving them out would have bought
two frames a second for an unsafe shader. That was taken out again.

So steps 6 and 9 were done together and before 5: a flattened picture of the
document with smaller copies, recomposited only where it changed. CLAUDE.md has
its rules under "The kept picture". **It has not been measured on the tablet
yet.** What to look for in the new table:

- "As it is" against "Without the canvas": what showing the picture costs.
- "All layers drawn again": what making the whole of it costs, which is what an
  opacity drag or a layer effect still pays on every frame.
- "Drawn the old way": the row above called "As it is", less step 3.
- Painting is not in the table. Each frame of a stroke loads and stores the whole
  stroke texture and the whole picture, however small the dab, because wgpu has no
  way to limit a pass to a region. If painting is slow where the table is fast,
  that is where to look.

Steps 7 and 8 are still to do.
