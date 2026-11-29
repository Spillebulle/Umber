//! Registration marks: where a cutter is told to look on a printed sheet.
//!
//! A print-and-cut machine reads a square and two L shaped corners off the
//! paper to learn where the print really sits, then moves the cut paths by the
//! difference. So the marks are not decoration. Their positions are numbers the
//! machine is *told* (the span between them), and the page has to hold them
//! exactly there.
//!
//! This module is that arithmetic and nothing else: millimetres from the page's
//! top left, no pixels, no PDF, no cutter. The sheet writer draws `fills` and
//! the cut command is built from `span`, so the two cannot disagree about where
//! a mark is.
//!
//! The geometry follows the Silhouette convention: the square sits at the top
//! left `INSET_MM` in from both edges, and the two Ls sit at the other two
//! corners of the rectangle the machine is told about, so the *span* is the page
//! less an inset on every side. An L is drawn as two thin filled rectangles
//! rather than a stroked path so that a viewer's line caps and joins cannot move
//! the corner the sensor is aiming at.

use glam::Vec2;

use crate::document::{Document, sane_dpi};

/// Distance from each page edge to the registration marks, in millimetres.
pub const INSET_MM: f32 = 10.0;
/// Side of the square mark.
pub const SQUARE_MM: f32 = 5.0;
/// Length of each arm of an L where nobody has said otherwise, which is
/// Silhouette Studio's own default.
pub const ARM_MM: f32 = 20.0;
/// The shortest and the longest an arm may be.
///
/// **Graphtec's figures, because Silhouette publishes none.** The machines
/// are Graphtec's underneath, and the CE5000's manual gives a mark length of
/// 5 to 20 mm and a line 0.3 to 1.0 mm thick. People who have shortened them
/// report 5 mm as failing sometimes and 8 to 10 mm as working, so the short
/// end is the machine's limit and not a recommendation.
pub const ARM_MIN_MM: f32 = 5.0;
pub const ARM_MAX_MM: f32 = ARM_MM;
/// Thickness of an arm at full length.
pub const STROKE_MM: f32 = 0.5;
/// Thickness of an arm shorter than [`THICK_BELOW_MM`]: a short mark gives
/// the sensor less to find, and a thicker line is what those who have
/// shortened theirs advise. Where the line changes is Umber's own judgement.
pub const THICK_STROKE_MM: f32 = 1.0;
pub const THICK_BELOW_MM: f32 = 12.0;

/// A mark length a file or a rail asked for, as one the machine takes. Not
/// a number at all reads as the default.
pub fn arm_within(mm: f32) -> f32 {
    if mm.is_nan() {
        ARM_MM
    } else {
        mm.clamp(ARM_MIN_MM, ARM_MAX_MM)
    }
}
/// Smallest span the machine will search for marks across.
pub const MIN_SPAN_MM: f32 = 60.0;

/// A rectangle in millimetres from the page's top left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RectMm {
    pub min: Vec2,
    pub max: Vec2,
}

impl RectMm {
    fn new(min: Vec2, max: Vec2) -> RectMm {
        RectMm { min, max }
    }

    /// Whether `other` lies wholly inside this rectangle, edges included.
    pub fn contains(&self, other: &RectMm) -> bool {
        other.min.x >= self.min.x
            && other.min.y >= self.min.y
            && other.max.x <= self.max.x
            && other.max.y <= self.max.y
    }
}

/// Why a page cannot carry marks.
///
/// There used to be a second reason, too wide for the cutter. How wide a
/// cutter is belongs to the machine and a page does not know which one it is
/// going to, so that is asked where the job is planned
/// (`cutjob::JobRefusal::PageTooWide`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NoMarks {
    TooSmall,
}

impl NoMarks {
    /// What to tell somebody, in a sentence with no symbols in it.
    pub fn sentence(self) -> &'static str {
        match self {
            NoMarks::TooSmall => {
                "This page is too small for registration marks. The cutter needs at least 60 mm between them."
            }
        }
    }
}

/// Where the marks sit on one page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Marks {
    /// Page size in millimetres.
    pub page: Vec2,
    /// Distance between the marks, which is what the machine is told.
    pub span: Vec2,
    /// Length of each arm of an L, within [`ARM_MIN_MM`] and [`ARM_MAX_MM`].
    /// The overlay, the print sheet and the cut job all read this one figure,
    /// because a sheet printed at one length and searched for at another is
    /// a search that fails.
    pub arm: f32,
}

impl Marks {
    pub fn for_page(width_mm: f32, height_mm: f32) -> Result<Marks, NoMarks> {
        // Written so NaN fails the first test rather than slipping past both.
        let span = Vec2::new(width_mm - 2.0 * INSET_MM, height_mm - 2.0 * INSET_MM);
        let large_enough = span.x >= MIN_SPAN_MM && span.y >= MIN_SPAN_MM;
        if !large_enough {
            return Err(NoMarks::TooSmall);
        }
        Ok(Marks {
            page: Vec2::new(width_mm, height_mm),
            span,
            arm: ARM_MM,
        })
    }

    /// These marks with arms of another length.
    pub fn with_arm(self, mm: f32) -> Marks {
        Marks {
            arm: arm_within(mm),
            ..self
        }
    }

    pub fn for_document(doc: &Document) -> Result<Marks, NoMarks> {
        let mm = mm_per_pixel(doc.dpi);
        Marks::for_page(doc.size.x as f32 * mm, doc.size.y as f32 * mm)
            .map(|m| m.with_arm(doc.mark_mm))
    }

    /// How thick the arms are drawn, which is also what the machine is told.
    pub fn stroke(&self) -> f32 {
        if self.arm < THICK_BELOW_MM {
            THICK_STROKE_MM
        } else {
            STROKE_MM
        }
    }

    pub fn origin(&self) -> Vec2 {
        Vec2::splat(INSET_MM)
    }

    pub fn cut_area(&self) -> RectMm {
        RectMm::new(self.origin(), self.origin() + self.span)
    }

    /// The square, then two arms for the top right L, then two for the bottom
    /// left, each a filled rectangle.
    pub fn fills(&self) -> [RectMm; 5] {
        let area = self.cut_area();
        let (arm, stroke) = (self.arm, self.stroke());
        let o = area.min;
        let square = RectMm::new(o, o + Vec2::splat(SQUARE_MM));

        // Top right: arms run left and down from the corner.
        let c = Vec2::new(area.max.x, area.min.y);
        let tr_across = RectMm::new(c + Vec2::new(-arm, 0.0), c + Vec2::new(0.0, stroke));
        let tr_down = RectMm::new(c + Vec2::new(-stroke, 0.0), c + Vec2::new(0.0, arm));

        // Bottom left: arms run right and up from the corner.
        let c = Vec2::new(area.min.x, area.max.y);
        let bl_across = RectMm::new(c + Vec2::new(0.0, -stroke), c + Vec2::new(arm, 0.0));
        let bl_up = RectMm::new(c + Vec2::new(0.0, -arm), c + Vec2::new(stroke, 0.0));

        [square, tr_across, tr_down, bl_across, bl_up]
    }

    /// Squares around the three marked corners that artwork must stay out of,
    /// because the sensor reads anything dark there as part of the mark. Each
    /// is as large as the arms are long, so shorter marks give room back.
    pub fn keep_clear(&self) -> [RectMm; 3] {
        let area = self.cut_area();
        let side = Vec2::splat(self.arm);
        let top_left = area.min;
        let top_right = Vec2::new(area.max.x - self.arm, area.min.y);
        let bottom_left = Vec2::new(area.min.x, area.max.y - self.arm);
        [top_left, top_right, bottom_left].map(|min| RectMm::new(min, min + side))
    }
}

/// Millimetres in one document pixel at `dpi`.
pub fn mm_per_pixel(dpi: f32) -> f32 {
    25.4 / sane_dpi(dpi)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn a4() -> Marks {
        Marks::for_page(210.0, 297.0).unwrap()
    }

    fn touches(r: &RectMm, p: Vec2) -> bool {
        p.x >= r.min.x && p.x <= r.max.x && p.y >= r.min.y && p.y <= r.max.y
    }

    #[test]
    fn a4_marks_are_where_the_machine_is_told_they_are() {
        let m = a4();
        assert_eq!(m.span, Vec2::new(190.0, 277.0));
        let f = m.fills();
        assert_eq!(f[0].min, Vec2::new(10.0, 10.0));
        assert_eq!(f[0].max, Vec2::new(15.0, 15.0));
        let area = m.cut_area();
        for r in f {
            assert!(area.contains(&r), "{r:?} outside {area:?}");
        }
    }

    #[test]
    fn each_l_is_two_arms_meeting_at_its_corner() {
        let f = a4().fills();
        let size = |r: &RectMm| {
            let s = r.max - r.min;
            (s.x.max(s.y), s.x.min(s.y))
        };
        for arm in &f[1..3] {
            assert!(touches(arm, Vec2::new(200.0, 10.0)));
            assert_eq!(size(arm), (20.0, 0.5));
        }
        for arm in &f[3..5] {
            assert!(touches(arm, Vec2::new(10.0, 287.0)));
            assert_eq!(size(arm), (20.0, 0.5));
        }
    }

    #[test]
    fn a_page_too_small_has_no_marks_and_a_wide_one_has() {
        assert_eq!(Marks::for_page(79.9, 200.0), Err(NoMarks::TooSmall));
        assert!(Marks::for_page(80.0, 80.0).is_ok());
        // Letter, and a sheet for the widest machine there is. Whether a
        // cutter reaches that far is the job's to say.
        assert!(Marks::for_page(215.9, 279.4).is_ok());
        assert!(Marks::for_page(609.6, 609.6).is_ok());
        assert_eq!(Marks::for_page(f32::NAN, 297.0), Err(NoMarks::TooSmall));
        assert_eq!(Marks::for_page(210.0, f32::NAN), Err(NoMarks::TooSmall));
        assert_eq!(Marks::for_page(-210.0, 297.0), Err(NoMarks::TooSmall));
        assert_eq!(Marks::for_page(210.0, -1.0), Err(NoMarks::TooSmall));
    }

    #[test]
    fn a_document_is_measured_by_its_resolution() {
        let mut doc = Document::new(2480, 3508);
        doc.dpi = 300.0;
        let m = Marks::for_document(&doc).unwrap();
        assert!((m.span.x - 189.97).abs() < 0.05, "{:?}", m.span);
        assert!((m.span.y - 277.01).abs() < 0.05, "{:?}", m.span);
    }

    #[test]
    fn keep_clear_covers_every_mark() {
        let m = a4();
        let clear = m.keep_clear();
        let area = m.cut_area();
        for q in clear {
            assert!(area.contains(&q));
        }
        for fill in m.fills() {
            assert!(
                clear.iter().any(|q| q.contains(&fill)),
                "{fill:?} is in no keep-clear square"
            );
        }
    }

    #[test]
    fn the_refusal_says_something_and_carries_no_dash() {
        let s = NoMarks::TooSmall.sentence();
        assert!(!s.is_empty());
        assert!(!s.contains('\u{2014}'));
    }

    #[test]
    fn shorter_marks_are_drawn_shorter_and_thicker_and_free_the_corners() {
        let m = a4().with_arm(8.0);
        assert_eq!(m.arm, 8.0);
        assert_eq!(m.stroke(), 1.0);
        let f = m.fills();
        // The square does not change, and the span does not either: the
        // corners the machine aims at are where they were.
        assert_eq!(f[0], a4().fills()[0]);
        assert_eq!(m.span, a4().span);
        let size = |r: &RectMm| {
            let d = r.max - r.min;
            (d.x.max(d.y), d.x.min(d.y))
        };
        for arm in &f[1..] {
            assert_eq!(size(arm), (8.0, 1.0));
        }
        for q in m.keep_clear() {
            assert_eq!(q.max - q.min, Vec2::splat(8.0));
        }
        for fill in f {
            assert!(m.keep_clear().iter().any(|q| q.contains(&fill)));
        }
        // The line thickens just under twelve millimetres.
        assert_eq!(a4().with_arm(12.0).stroke(), 0.5);
        assert_eq!(a4().with_arm(11.9).stroke(), 1.0);
    }

    #[test]
    fn a_mark_length_is_held_inside_what_the_machine_takes() {
        assert_eq!(arm_within(2.0), 5.0);
        assert_eq!(arm_within(40.0), 20.0);
        assert_eq!(arm_within(f32::NAN), 20.0);
        assert_eq!(arm_within(f32::INFINITY), 20.0);
        assert_eq!(arm_within(f32::NEG_INFINITY), 5.0);
        assert_eq!(a4().arm, 20.0);
        let mut doc = Document::new(2480, 3508).with_marks(true);
        doc.dpi = 300.0;
        doc.mark_mm = 9.0;
        assert_eq!(Marks::for_document(&doc).unwrap().arm, 9.0);
        doc.mark_mm = 1.0;
        assert_eq!(Marks::for_document(&doc).unwrap().arm, 5.0);
    }
}
