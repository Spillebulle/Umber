//! Which parts of the flattened document are out of date.
//!
//! The window is drawn from a kept picture of the finished document and not
//! from its layers. Walking the stack costs a page-table read and a load for
//! every layer of every pixel, and on a tablet that is slow at any size of
//! stack: a Mali-G52 took 160 ms to draw *one empty layer* across half its
//! screen. Reading one picture through the chip's own filter is what it is
//! built for. So the stack is walked only where something changed, at one
//! document pixel to one pixel of the picture, and the window reads the result.
//!
//! This file is the bookkeeping and has no GPU in it. `canvas.rs` draws.
//!
//! **Everything errs towards drawing again.** A cell marked for nothing costs a
//! little time; one that should have been marked is a piece of the picture that
//! stays wrong until something else happens to touch it. So a change whose
//! extent is not known marks the whole page.

use glam::{UVec2, Vec2};
use umber_core::geom::PixelRect;

/// The side of one cell, in document pixels.
const CELL: u32 = 64;

/// The most document pixels a picture is kept for.
///
/// It holds four bytes a pixel and a third more for the smaller copies, so this
/// is 128 MB. A larger document is drawn from its layers, as every one used to
/// be.
pub(crate) const MAX_PIXELS: u64 = 24 << 20;

/// What has to be drawn again, and what the stroke in progress has covered.
pub(crate) struct Marks {
    size: UVec2,
    cells: UVec2,
    stale: Vec<bool>,
    /// Cells the scratch holds something in. The stroke is drawn into the
    /// picture before it is in any layer, so taking it out again has to draw
    /// all of these.
    wet: Vec<bool>,
    /// For each smaller copy, the part of the document it no longer matches.
    smaller: Vec<Option<PixelRect>>,
    /// Everything was marked since the last frame, and for how many frames
    /// running.
    spoiled: bool,
    run: u32,
}

impl Marks {
    pub fn new(size: UVec2) -> Self {
        let cells = size.map(|v| v.div_ceil(CELL)).max(UVec2::ONE);
        let count = (cells.x * cells.y) as usize;
        Self {
            size,
            cells,
            stale: vec![true; count],
            wet: vec![false; count],
            smaller: vec![Some(whole(size)); (levels(size) - 1) as usize],
            spoiled: true,
            run: 0,
        }
    }

    /// The whole page has to be drawn again.
    pub fn spoil(&mut self) {
        self.stale.fill(true);
        self.spoiled = true;
    }

    /// There is a new picture with nothing in it. The stroke is where it was.
    pub fn renew(&mut self) {
        self.stale.fill(true);
        self.smaller.fill(Some(whole(self.size)));
    }

    /// One rectangle of it does.
    pub fn mark(&mut self, rect: PixelRect) {
        for at in self.over(rect) {
            self.stale[at] = true;
        }
    }

    /// A dab has landed in the scratch, with every pixel of it inside `half` of
    /// `centre`.
    pub fn dab(&mut self, centre: Vec2, half: f32) {
        let page = self.size.as_vec2();
        let lo = (centre - half).floor().clamp(Vec2::ZERO, page);
        let hi = (centre + half).ceil().clamp(Vec2::ZERO, page);
        // Not a number, or off the page.
        if !lo.cmplt(hi).all() {
            return;
        }
        let rect = PixelRect {
            x: lo.x as u32,
            y: lo.y as u32,
            width: (hi.x - lo.x) as u32,
            height: (hi.y - lo.y) as u32,
        };
        for at in self.over(rect) {
            self.stale[at] = true;
            self.wet[at] = true;
        }
    }

    /// The stroke in the scratch is drawn differently from before.
    pub fn restyle(&mut self) {
        for (stale, wet) in self.stale.iter_mut().zip(&self.wet) {
            *stale |= wet;
        }
    }

    /// The scratch has been wiped.
    pub fn dry(&mut self) {
        self.restyle();
        self.wet.fill(false);
    }

    /// Called once a frame: how many frames in a row, this one included, have
    /// found the whole page spoiled.
    pub fn frame(&mut self) -> u32 {
        self.run = if self.spoiled { self.run + 1 } else { 0 };
        self.spoiled = false;
        self.run
    }

    /// How many pixels of `seen` have to be drawn again, in whole cells.
    pub fn pending(&self, seen: PixelRect) -> u64 {
        let cells = self.over(seen).filter(|&at| self.stale[at]).count();
        cells as u64 * u64::from(CELL * CELL)
    }

    /// The parts of `seen` to draw again, which this takes to have been drawn.
    ///
    /// Whole cells, clipped to the page, no two overlapping. Neighbours in a row
    /// are one piece, and so are equal runs in rows one under another.
    pub fn take(&mut self, seen: PixelRect) -> Vec<PixelRect> {
        let Some((lo, hi)) = self.span(seen) else {
            return Vec::new();
        };
        let mut out: Vec<PixelRect> = Vec::new();
        // Where in `out` the last row's pieces begin.
        let mut above = 0;
        for y in lo.y..hi.y {
            let row = out.len();
            let mut x = lo.x;
            while x < hi.x {
                let from = x;
                while x < hi.x && std::mem::take(&mut self.stale[(y * self.cells.x + x) as usize]) {
                    x += 1;
                }
                if x == from {
                    x += 1;
                    continue;
                }
                let left = from * CELL;
                let width = (x * CELL).min(self.size.x) - left;
                let top = y * CELL;
                let height = ((y + 1) * CELL).min(self.size.y) - top;
                let joins = out[above..]
                    .iter_mut()
                    .find(|r| r.x == left && r.width == width && r.y + r.height == top);
                match joins {
                    Some(r) => r.height += height,
                    None => out.push(PixelRect {
                        x: left,
                        y: top,
                        width,
                        height,
                    }),
                }
            }
            // A piece that has just been lengthened sits before `row`, so the
            // search starts at the first that could still be joined.
            above = (above..row)
                .find(|&i| out[i].y + out[i].height == ((y + 1) * CELL).min(self.size.y))
                .unwrap_or(row);
        }
        for rect in &out {
            for held in &mut self.smaller {
                *held = Some(held.map_or(*rect, |h| umber_core::transform::union(h, *rect)));
            }
        }
        out
    }

    /// The part of smaller copy `level` to make again, in *its* pixels, which
    /// this takes to have been made. Level 1 is the first.
    pub fn take_smaller(&mut self, level: u32) -> Option<PixelRect> {
        let rect = self.smaller.get_mut(level as usize - 1)?.take()?;
        let size = level_size(self.size, level);
        // Two pixels round: one for the filter, and one because an odd size is
        // rounded down and the copy is then not quite a half.
        let lo = |v: u32| (v >> level).saturating_sub(2);
        let hi = |v: u32, end: u32| ((v >> level) + 3).min(end);
        let (x, y) = (lo(rect.x), lo(rect.y));
        Some(PixelRect {
            x,
            y,
            width: hi(rect.x + rect.width, size.x) - x,
            height: hi(rect.y + rect.height, size.y) - y,
        })
    }

    /// The cells `rect` reaches, as a half-open range. `None` where it is off
    /// the page.
    fn span(&self, rect: PixelRect) -> Option<(UVec2, UVec2)> {
        let lo = UVec2::new(rect.x, rect.y) / CELL;
        let end = UVec2::new(
            rect.x.saturating_add(rect.width),
            rect.y.saturating_add(rect.height),
        );
        let hi = end.map(|v| v.div_ceil(CELL)).min(self.cells);
        (rect.width > 0 && rect.height > 0 && lo.cmplt(hi).all()).then_some((lo, hi))
    }

    fn over(&self, rect: PixelRect) -> impl Iterator<Item = usize> + use<> {
        let (lo, hi) = self.span(rect).unwrap_or_default();
        let across = self.cells.x;
        (lo.y..hi.y).flat_map(move |y| (lo.x..hi.x).map(move |x| (y * across + x) as usize))
    }
}

pub(crate) fn whole(size: UVec2) -> PixelRect {
    PixelRect {
        x: 0,
        y: 0,
        width: size.x,
        height: size.y,
    }
}

/// How many sizes of picture a document of `size` has, the full one included.
pub(crate) fn levels(size: UVec2) -> u32 {
    u32::BITS - size.max_element().max(1).leading_zeros()
}

/// How large smaller copy `level` is.
pub(crate) fn level_size(size: UVec2, level: u32) -> UVec2 {
    (size >> level).max(UVec2::ONE)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZE: UVec2 = UVec2::new(700, 500);

    fn rect(x: u32, y: u32, width: u32, height: u32) -> PixelRect {
        PixelRect {
            x,
            y,
            width,
            height,
        }
    }

    fn fresh() -> Marks {
        let mut marks = Marks::new(SIZE);
        marks.take(whole(SIZE));
        marks
    }

    fn covered(pieces: &[PixelRect]) -> Vec<u8> {
        let mut page = vec![0u8; (SIZE.x * SIZE.y) as usize];
        for p in pieces {
            for y in p.y..p.y + p.height {
                for x in p.x..p.x + p.width {
                    page[(y * SIZE.x + x) as usize] += 1;
                }
            }
        }
        page
    }

    #[test]
    fn a_new_picture_is_drawn_whole_and_then_not_again() {
        let mut marks = Marks::new(SIZE);
        assert_eq!(marks.take(whole(SIZE)), [whole(SIZE)]);
        assert_eq!(marks.take(whole(SIZE)), []);
        marks.spoil();
        assert_eq!(marks.take(whole(SIZE)), [whole(SIZE)]);
    }

    /// Any set of marks comes back with every marked pixel in it once, and
    /// nothing a whole cell away from one.
    #[test]
    fn the_pieces_are_the_marked_cells_and_no_pixel_twice() {
        let mut seed = 7u32;
        let mut next = |n: u32| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) % n
        };
        for _ in 0..200 {
            let mut marks = fresh();
            let rects: Vec<_> = (0..1 + next(6))
                .map(|_| {
                    let (x, y) = (next(SIZE.x), next(SIZE.y));
                    rect(x, y, 1 + next(SIZE.x - x), 1 + next(200.min(SIZE.y - y)))
                })
                .collect();
            for r in &rects {
                marks.mark(*r);
            }
            let want = |x: u32, y: u32| {
                rects.iter().any(|r| {
                    let (cx, cy) = (x / CELL, y / CELL);
                    cx >= r.x / CELL
                        && cx <= (r.x + r.width - 1) / CELL
                        && cy >= r.y / CELL
                        && cy <= (r.y + r.height - 1) / CELL
                })
            };
            let got = covered(&marks.take(whole(SIZE)));
            for y in 0..SIZE.y {
                for x in 0..SIZE.x {
                    let n = got[(y * SIZE.x + x) as usize];
                    assert_eq!(n, u8::from(want(x, y)), "{rects:?} at {x}, {y}");
                }
            }
        }
    }

    /// What is not in view waits, and is still there when it comes into view.
    #[test]
    fn what_is_out_of_view_waits_its_turn() {
        let mut marks = Marks::new(SIZE);
        let left = rect(0, 0, 320, 500);
        assert_eq!(marks.pending(left), 5 * 8 * u64::from(CELL * CELL));
        assert_eq!(marks.take(left), [left]);
        assert_eq!(marks.pending(left), 0);
        assert_eq!(marks.take(whole(SIZE)), [rect(320, 0, 380, 500)]);
    }

    /// A stroke is in the picture before it is in a layer, so wiping the scratch
    /// has to draw again everywhere it had been.
    #[test]
    fn wiping_the_stroke_draws_everywhere_it_was() {
        let mut marks = fresh();
        marks.dab(Vec2::new(100.0, 100.0), 10.0);
        marks.dab(Vec2::new(400.0, 300.0), 10.0);
        let both = marks.take(whole(SIZE));
        assert_eq!(both.len(), 2);
        marks.dab(Vec2::new(420.0, 300.0), 2.0);
        assert_eq!(marks.take(whole(SIZE)).len(), 1);
        marks.restyle();
        assert_eq!(marks.take(whole(SIZE)), both);
        marks.dry();
        assert_eq!(marks.take(whole(SIZE)), both);
        marks.dry();
        assert_eq!(marks.take(whole(SIZE)), []);

        // A picture made part way through a stroke still has to lose it.
        marks.dab(Vec2::new(100.0, 100.0), 10.0);
        marks.renew();
        assert_eq!(marks.take(whole(SIZE)), [whole(SIZE)]);
        marks.dry();
        assert_eq!(marks.take(whole(SIZE)), both[..1]);
    }

    #[test]
    fn a_dab_anywhere_at_all_is_safe() {
        for at in [f32::NAN, f32::INFINITY, -1e30, 1e30, -5.0, 705.0] {
            for half in [f32::NAN, 0.0, 3.0, f32::INFINITY] {
                let mut marks = fresh();
                marks.dab(Vec2::splat(at), half);
                marks.take(whole(SIZE));
            }
        }
        let mut marks = fresh();
        marks.dab(Vec2::new(-5.0, 498.0), 6.0);
        assert_eq!(marks.take(whole(SIZE)), [rect(0, 448, 64, 52)]);
    }

    /// Every pixel of a smaller copy that reads a changed pixel is made again.
    #[test]
    fn a_smaller_copy_follows_what_was_drawn() {
        let mut marks = fresh();
        for level in 1..levels(SIZE) {
            assert_eq!(
                marks.take_smaller(level),
                Some(whole(level_size(SIZE, level)))
            );
            assert_eq!(marks.take_smaller(level), None);
        }
        marks.mark(rect(650, 100, 1, 1));
        marks.take(whole(SIZE));
        for level in 1..levels(SIZE) {
            let size = level_size(SIZE, level);
            let got = marks.take_smaller(level).unwrap();
            assert!(got.x + got.width <= size.x && got.y + got.height <= size.y);
            // The cell the mark is in, as the copy is sampled: by proportion.
            let lo = Vec2::new(640.0, 64.0) / SIZE.as_vec2() * size.as_vec2();
            let hi = Vec2::new(700.0, 128.0) / SIZE.as_vec2() * size.as_vec2();
            assert!(got.x as f32 <= (lo.x - 0.5).max(0.0), "{level}: {got:?}");
            assert!(got.y as f32 <= (lo.y - 0.5).max(0.0), "{level}: {got:?}");
            assert!((got.x + got.width) as f32 >= (hi.x + 0.5).min(size.x as f32));
            assert!((got.y + got.height) as f32 >= (hi.y + 0.5).min(size.y as f32));
        }
        assert_eq!(marks.take_smaller(levels(SIZE)), None);
    }

    #[test]
    fn a_page_spoiled_frame_after_frame_is_counted() {
        let mut marks = Marks::new(SIZE);
        assert_eq!(marks.frame(), 1);
        assert_eq!(marks.frame(), 0);
        marks.spoil();
        assert_eq!(marks.frame(), 1);
        marks.spoil();
        assert_eq!(marks.frame(), 2);
        marks.mark(rect(0, 0, 5, 5));
        assert_eq!(marks.frame(), 0);
    }
}
