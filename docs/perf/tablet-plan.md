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

Nothing in them was measured on a tablet. Every tablet figure is an estimate.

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
