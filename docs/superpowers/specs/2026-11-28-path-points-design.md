# Choosing several points of a path

## What was asked

On a Cut or Plot path, drawn by hand or traced, more than one point can be
chosen at once. The chosen points can be dragged together, transformed together
and deleted together. They are chosen by Ctrl-click, or by sweeping the Select
tool's rectangle, ellipse, lasso or polygon over them.

Decided with the artist:

- Ctrl-click adds a point to the choice or takes it out, in Draw and in Edit.
- There is no Ctrl+T. The Transform tool (T) is what transforms the points.
- The Select tool chooses points only where the active layer is a vector layer.
  Anywhere else it makes the pixel selection it always did.
- A sweep works on a path too long to mark every point of.

## Approaches

1. **A set of points on the picked path, held by the Path tool's model.** The
   tool already holds one pick (a path and perhaps one node), draws that path
   in the accent, previews one dragged path and commits one record swap. A set
   of node indices on that same path rides on all of it. Picked.
2. A set spanning several paths. More general, and it needs the preview, the
   marks, the drag and the watch to carry several paths each. Left for later;
   nothing in (1) has to be undone to get there.
3. A separate "point selection" beside the pixel selection, owned by the
   Select tool. Two models of which points are picked, and the Path tool's
   Delete and drag would have to read the other one. Refused.

## The design

**The model** (`pathtool.rs`). `chosen: Vec<usize>`, sorted, of nodes on
`pick.path`. It holds two or more or nothing: a choice of one is `pick.node`,
as before, so every single-node rule (handles, Corner, Smooth) is untouched.
Every write of the pick that is not a deliberate keep clears it.

- A press on a node: plain, on an unchosen node, picks it alone and drags it.
  On a chosen node it drags all of them, and a tap picks that one alone. With
  Ctrl an unchosen node joins the choice at the press, a chosen node leaves it
  on a tap, and a drag moves all of them either way.
- Delete takes every chosen node off in one edit. Where too few are left the
  path goes.
- Escape drops the choice before the node and the path.
- `choose_within(inside, op)` is the sweep. Replace takes the line with the
  most points inside (the picked one on a tie); Add, Subtract and Intersect
  work on the picked path. A sweep over nothing lets go.

**The Select tool.** The gesture is the selection draft, unchanged. At the
press the editor notes whether the active layer is a vector layer; at the
finish such a draft's outline is tested against the points (nonzero winding,
`pathedit::ring_contains`) and the pixel selection is left as it stood. The op
is the draft's own: Shift adds, Ctrl subtracts, both intersect.

**The Transform tool.** With two or more points chosen, or a path picked with
no point chosen (every node of it), a box is drawn round them: the frame and
handles the floating transform draws, from `umber_core::Transform` over the
points' bounds. A press takes hold of it by `Transform::grab`; the drag maps
the points through the matrix (handles by its linear part) into the dragged
copy; the release is one "Edit paths" entry and the box is measured again.
Outside the box turns, once the pointer has travelled past the tap slop. Shift
keeps a corner drag uniform. With nothing to transform the tool does what it
did, which on a vector layer is the lift's refusal.

**Keeping the pick across tools.** Going from Path to Select or Transform
settles the draft and keeps the pick. Any other tool lets go.

**Keys.** Delete and Escape reach the choice with Select or Transform in hand,
only while points are chosen.

**Marks.** A chosen point is drawn filled. Past the mark cap only the chosen
points are marked, up to the cap. Marks and the picked line are drawn with
Path, Select or Transform in hand while there is a pick.

## Not built

A choice across several paths. Flip buttons on the point box. Corner and
Smooth over a whole choice. Hitting a point where marks are capped off (a
sweep, the Transform tool and Delete still work there).
