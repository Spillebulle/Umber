//! The registration marks' pop-up: one rail for how long the marks are.
//!
//! Raised by [`Editor::toggle_sheet_marks`] when the marks are switched on,
//! which is the moment the question is live. It holds no state of its own:
//! the length is the document's ([`umber_core::Document::mark_mm`]), written
//! as the rail moves, and the overlay, the print sheet and the cut job all
//! read it through `sheet::Marks`, so the corners on the canvas are redrawn
//! under the pop-up while it is dragged.
//!
//! **It paints no backdrop.** The whole point of the rail is to be judged
//! against the page behind it, and a dimmed page is the wrong thing to judge
//! against. The modal still refuses input to everything else, painted or not.

use egui::Ui;
use umber_core::sheet::{ARM_MAX_MM, ARM_MIN_MM, THICK_BELOW_MM, arm_within};

use crate::controls;
use crate::editor::Editor;
use crate::tabs;
use crate::tabs::FitModal as _;
use crate::theme::{Palette, text};
use crate::widgets;

const WIDTH: f32 = 320.0;
const ADVICE: &str = "Shorter marks leave more room for artwork. If the cutter cannot find them, \
                      make them longer.";
const THICKER: &str = "Marks this short are printed with a thicker line, so the cutter has more \
                       to find.";
const REPRINT: &str = "Print the sheet again after changing this.";

/// Draw the pop-up, if it is up.
pub fn show(root: &mut Ui, p: &Palette, ed: &mut Editor) {
    if !ed.marks_popup {
        return;
    }
    // The marks went away under it: a tab switch, a resize that left no room.
    if !ed.doc.marks {
        ed.marks_popup = false;
        return;
    }
    let before = arm_within(ed.doc.mark_mm);
    let mut length = before;
    let mut done = false;
    let mut remove = false;

    let modal = egui::Modal::new(egui::Id::new("registration-marks"))
        .frame(tabs::dialog_frame(p))
        .backdrop_color(egui::Color32::TRANSPARENT)
        .show_fitted(root.ctx(), |ui| {
            ui.set_width(WIDTH);
            ui.label(
                egui::RichText::new("Registration marks")
                    .size(text::CONTROL)
                    .color(p.text_strong)
                    .strong(),
            );
            ui.add_space(12.0);
            let span = ARM_MIN_MM..=ARM_MAX_MM;
            widgets::typed_row(
                ui,
                p,
                &mut length,
                &widgets::Rail {
                    label: "Mark length",
                    span: span.clone(),
                    limit: span,
                    log: false,
                    snap: 1.0,
                    deferred: false,
                    figure: widgets::Figure::new(1.0, " mm", 0),
                },
            );
            ui.add_space(8.0);
            caption(ui, p, ADVICE);
            if arm_within(length) < THICK_BELOW_MM {
                ui.add_space(4.0);
                caption(ui, p, THICKER);
            }
            ui.add_space(4.0);
            caption(ui, p, REPRINT);
            ui.add_space(16.0);
            // Inside a `horizontal`, for `canvasdlg`'s reason.
            ui.horizontal(|ui| {
                if tabs::button(ui, p, "Remove marks", false) {
                    remove = true;
                }
                controls::button_row(ui, |ui| {
                    if tabs::button(ui, p, "Done", true) {
                        done = true;
                    }
                });
            });
        });

    let length = arm_within(length);
    if length != before {
        ed.doc.mark_mm = length;
        ed.mark_modified();
    }
    if remove {
        // The command's own route, so the tab is marked and the pop-up
        // closed by the one thing that switches marks off.
        ed.toggle_sheet_marks();
    } else if done || modal.should_close() {
        ed.marks_popup = false;
    }
}

fn caption(ui: &mut Ui, p: &Palette, label: &str) {
    ui.add(
        egui::Label::new(
            egui::RichText::new(label)
                .size(text::SMALL)
                .color(p.text_dim),
        )
        .wrap(),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeKind;
    use egui::{Pos2, Rect, pos2, vec2};
    use umber_core::Document;

    struct Harness {
        ctx: egui::Context,
        palette: Palette,
        now: f64,
    }

    /// Every piece of text a frame drew, with where it was drawn.
    struct Shot {
        words: Vec<(String, Rect)>,
    }

    impl Shot {
        fn has(&self, text: &str) -> bool {
            self.words.iter().any(|(w, _)| w == text)
        }

        fn at(&self, text: &str) -> Pos2 {
            self.words
                .iter()
                .find(|(w, _)| w == text)
                .unwrap_or_else(|| panic!("{text} was not drawn: {:?}", self.all()))
                .1
                .center()
        }

        fn all(&self) -> Vec<&str> {
            self.words.iter().map(|(w, _)| w.as_str()).collect()
        }
    }

    fn texts(shape: &egui::Shape, out: &mut Vec<(String, Rect)>) {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| texts(s, out)),
            egui::Shape::Text(t) => {
                // A wrapped caption is one galley of several rows; joined
                // with spaces it is the sentence that was asked for.
                let said = t.galley.text().replace('\n', " ");
                out.push((said, t.visual_bounding_rect()));
            }
            _ => {}
        }
    }

    impl Harness {
        fn new() -> Self {
            let ctx = egui::Context::default();
            let palette = Palette::of(ThemeKind::Graphite);
            crate::theme::install_fonts(&ctx);
            crate::theme::apply(&ctx, &palette);
            Self {
                ctx,
                palette,
                now: 0.0,
            }
        }

        fn frame(&mut self, ed: &mut Editor, events: Vec<egui::Event>) -> Shot {
            self.now += 0.05;
            let output = self.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 700.0))),
                    time: Some(self.now),
                    events,
                    ..Default::default()
                },
                |ui| show(ui, &self.palette, ed),
            );
            let mut words = Vec::new();
            for clipped in &output.shapes {
                texts(&clipped.shape, &mut words);
            }
            Shot { words }
        }

        fn settled(&mut self, ed: &mut Editor) -> Shot {
            self.frame(ed, Vec::new());
            self.frame(ed, Vec::new())
        }

        fn press(&mut self, ed: &mut Editor, label: &str) -> Shot {
            let at = self.settled(ed).at(label);
            let button = |pressed| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            self.frame(ed, vec![egui::Event::PointerMoved(at)]);
            self.frame(ed, vec![button(true)]);
            self.frame(ed, vec![button(false)])
        }
    }

    /// A4 at 300 dpi, with room for marks and none yet.
    fn a4() -> Editor {
        let mut ed = Editor::default();
        ed.doc = Document::new(2480, 3508).with_dpi(300.0);
        ed
    }

    #[test]
    fn switching_the_marks_on_raises_the_pop_up_and_off_takes_it_down() {
        let mut ed = a4();
        assert!(!ed.marks_popup);
        ed.toggle_sheet_marks();
        assert!(ed.doc.marks && ed.marks_popup);
        let shot = Harness::new().settled(&mut ed);
        assert!(shot.has("Registration marks"), "{:?}", shot.all());
        assert!(shot.has("Mark length"), "{:?}", shot.all());
        assert!(shot.has("20 mm"), "{:?}", shot.all());
        assert!(!shot.has(THICKER), "twenty millimetres is not short");
        ed.toggle_sheet_marks();
        assert!(!ed.doc.marks && !ed.marks_popup);
    }

    #[test]
    fn a_page_with_no_room_raises_no_pop_up() {
        let mut ed = Editor::default();
        ed.doc = Document::new(300, 300).with_dpi(300.0);
        ed.toggle_sheet_marks();
        assert!(!ed.doc.marks && !ed.marks_popup);
    }

    #[test]
    fn done_closes_it_and_keeps_the_marks() {
        let mut h = Harness::new();
        let mut ed = a4();
        ed.toggle_sheet_marks();
        h.press(&mut ed, "Done");
        assert!(!ed.marks_popup);
        assert!(ed.doc.marks);
        // Nothing is drawn once it is down.
        assert!(h.settled(&mut ed).words.is_empty());
    }

    #[test]
    fn remove_marks_switches_them_off() {
        let mut h = Harness::new();
        let mut ed = a4();
        ed.toggle_sheet_marks();
        h.press(&mut ed, "Remove marks");
        assert!(!ed.doc.marks && !ed.marks_popup);
    }

    #[test]
    fn a_short_mark_says_its_line_is_thicker_and_a_stray_length_is_shown_at_the_bound() {
        let mut h = Harness::new();
        let mut ed = a4();
        ed.toggle_sheet_marks();
        ed.doc.mark_mm = 8.0;
        let shot = h.settled(&mut ed);
        assert!(shot.has("8 mm"), "{:?}", shot.all());
        assert!(shot.has(THICKER), "{:?}", shot.all());
        assert_eq!(ed.doc.mark_mm, 8.0, "a still frame moved the length");
        // A length no file could have written is shown at the bound, which
        // is where everything that draws or sends the marks reads it.
        ed.doc.mark_mm = 90.0;
        let shot = h.settled(&mut ed);
        assert!(shot.has("20 mm"), "{:?}", shot.all());
    }

    #[test]
    fn marks_that_go_away_take_the_pop_up_with_them() {
        let mut h = Harness::new();
        let mut ed = a4();
        ed.toggle_sheet_marks();
        ed.doc.marks = false;
        assert!(h.settled(&mut ed).words.is_empty());
        assert!(!ed.marks_popup);
    }
}
