//! Settings, Performance: what this machine is, what a frame costs on it, and
//! the button that finds out which part of a frame it is.
//!
//! [`crate::perf`] decides everything and this paints it. The table is the point:
//! whoever needs it may have a tablet and no computer, so it has to fit one
//! screenshot with the facts beside it, and [`a_report_fits_without_scrolling`]
//! holds it to that.
//!
//! [`a_report_fits_without_scrolling`]: tests::a_report_fits_without_scrolling

use crate::controls;
use crate::editor::Editor;
use crate::perf::{self, Phase, Report, Stat};
use crate::theme::{Palette, metrics, text};
use crate::widgets;
use egui::{Align2, FontId, Frame, Margin, Sense, Stroke, vec2};
use std::time::Duration;

/// How many frames the figures on the page are taken over.
const LATELY: u64 = 60;
/// How often they are brought up to date with nobody touching anything.
const REFRESH: Duration = Duration::from_millis(250);

const ROW: f32 = 20.0;
/// What a fact is called, before what it is.
const FACT: f32 = 110.0;
/// A column of figures, where there is room for it.
const FIGURE: f32 = 84.0;

pub fn pane(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    ed.perf.watch();
    ui.spacing_mut().item_spacing.y = 2.0;

    if let Some(report) = ed.perf.report.take() {
        let dismissed = report_page(ui, p, ed, &report);
        if dismissed {
            ed.perf.dismiss();
        } else {
            ed.perf.report = Some(report);
        }
        return;
    }
    ui.ctx().request_repaint_after(REFRESH);

    controls::section(ui, p, "This device");
    facts(ui, p, ed);

    ui.add_space(14.0);
    controls::section(ui, p, "The last frames drawn");
    live(ui, p, ed);

    ui.add_space(14.0);
    controls::section(ui, p, "Find out what is slow");
    controls::note(
        ui,
        p,
        "Draws your document several ways, leaving out one part at a time, and \
         shows how fast each was. It takes about 20 seconds, longer on a slow \
         device. Parts of the screen come and go while it runs. Your document \
         and your view of it are not changed.",
    );
    ui.add_space(8.0);
    let busy = ed.measure_busy();
    ui.horizontal(|ui| {
        if controls::text_button(ui, p, "Measure this device", true, busy.is_none()).clicked()
            && busy.is_none()
        {
            ed.perf.start();
            ui.ctx().request_repaint();
        }
        let said = busy
            .map(perf::Busy::sentence)
            .or(ed.perf.stopped.map(perf::Stop::sentence));
        if let Some(said) = said {
            ui.add_space(6.0);
            controls::note(ui, p, said);
        }
    });
}

fn facts(ui: &mut egui::Ui, p: &Palette, ed: &Editor) {
    let machine = &ed.perf.machine;
    fact(
        ui,
        p,
        "Graphics",
        &format!("{}, {}", machine.adapter, machine.backend),
    );
    fact(ui, p, "Driver", &machine.driver);
    if let Some(ground) = ed.perf.ground {
        let (w, h) = ground.window;
        fact(
            ui,
            p,
            "Window",
            &format!("{w} x {h} pixels, scale {:.2}", ground.scale),
        );
    }
    fact(ui, p, "Present mode", &machine.present);
    let yes = |b: bool| if b { "yes" } else { "no" };
    fact(
        ui,
        p,
        "Features",
        &format!(
            "Timestamps: {}. Half floats: {}.",
            yes(machine.timestamps),
            yes(machine.half_floats)
        ),
    );
}

fn fact(ui: &mut egui::Ui, p: &Palette, name: &str, value: &str) {
    ui.horizontal_top(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(FACT, 16.0), Sense::hover());
        ui.painter().text(
            rect.left_top() - vec2(0.0, 0.5),
            Align2::LEFT_TOP,
            name,
            FontId::proportional(text::SMALL),
            p.text_dim,
        );
        // Wrapped outright: a driver's name is as long as its maker likes.
        ui.add(
            egui::Label::new(
                egui::RichText::new(if value.is_empty() {
                    "not reported"
                } else {
                    value
                })
                .size(text::SMALL)
                .color(p.text),
            )
            .wrap(),
        );
    });
}

/// One line of a table: a name and figures ranged right.
fn line(ui: &mut egui::Ui, p: &Palette, name: &str, figures: &[String], heading: bool) {
    let width = ui.available_width();
    let column = FIGURE.min(width * 0.6 / figures.len().max(1) as f32);
    let (rect, _) = ui.allocate_exact_size(vec2(width, ROW), Sense::hover());
    let (ink, size) = if heading {
        (p.text_dim, text::TINY)
    } else {
        (p.text, text::SMALL)
    };
    let font = FontId::proportional(size);
    let mut right = rect.right();
    for figure in figures.iter().rev() {
        ui.painter().text(
            egui::pos2(right, rect.center().y),
            Align2::RIGHT_CENTER,
            figure,
            font.clone(),
            if heading { ink } else { p.text_strong },
        );
        right -= column;
    }
    ui.painter()
        .with_clip_rect(egui::Rect::from_min_max(
            rect.min,
            egui::pos2(right, rect.max.y),
        ))
        .text(rect.left_center(), Align2::LEFT_CENTER, name, font, ink);
    ui.painter().hline(
        rect.x_range(),
        rect.bottom(),
        Stroke::new(1.0, if heading { p.border } else { p.rail }),
    );
}

fn live(ui: &mut egui::Ui, p: &Palette, ed: &Editor) {
    let frames = &ed.perf.frames;
    let (from, to) = (frames.next().saturating_sub(LATELY), frames.next());
    let pair = |stat: Option<Stat>| match stat {
        Some(s) => vec![perf::ms(s.median), perf::ms(s.worst)],
        None => vec!["n/a".to_owned(), "n/a".to_owned()],
    };
    line(
        ui,
        p,
        "Milliseconds",
        &["Middle".to_owned(), "Worst".to_owned()],
        true,
    );
    for phase in Phase::ALL {
        let stat = frames.stat(from, to, |f| Some(f.phase[phase as usize]));
        line(ui, p, phase.label(), &pair(stat), false);
    }
    let total = frames.stat(from, to, |f| Some(f.total));
    line(ui, p, "The whole frame", &pair(total), false);
    let gpu = frames.stat(from, to, |f| f.gpu);
    line(ui, p, "Graphics chip", &pair(gpu), false);
}

/// The table. Answers whether it was put away.
fn report_page(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor, report: &Report) -> bool {
    facts(ui, p, ed);
    fact(ui, p, "Document", &report.document);
    fact(
        ui,
        p,
        "Umber",
        &format!(
            "{} on {} {}",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    );
    ui.add_space(8.0);

    let heading = ["Frames a second", "CPU ms", "GPU ms", "Worst ms"];
    line(ui, p, "Drawn", &heading.map(str::to_owned), true);
    for row in &report.rows {
        let gpu = row
            .gpu
            .map_or_else(|| "n/a".to_owned(), |gpu| perf::ms(gpu.median));
        line(
            ui,
            p,
            row.config.label(),
            &[
                perf::rate(row.per_second),
                perf::ms(row.cpu.median),
                gpu,
                perf::ms(row.total.worst),
            ],
            false,
        );
    }
    ui.add_space(8.0);
    controls::note(
        ui,
        p,
        "CPU and GPU are the middle of all the frames. If a line is much faster \
         than the first one, what it changed is what is slow. No line can be \
         faster than the screen refreshes, and at that speed GPU can include \
         waiting for it.",
    );
    ui.add_space(8.0);

    let mut dismissed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = metrics::BUTTON_GAP;
        if controls::text_button(ui, p, "Copy details", true, true).clicked() {
            ed.perf.copied = Some(copy(ui.ctx(), perf::details(&ed.perf.machine, report)));
        }
        dismissed = controls::text_button(ui, p, "Close this table", false, true).clicked();
        match &ed.perf.copied {
            None => {}
            Some(Ok(())) => controls::note(ui, p, "Copied. Paste it where you need it."),
            Some(Err(why)) => controls::note(ui, p, why),
        }
    });
    dismissed
}

/// Put `details` on the system's clipboard.
///
/// Android's is Java's. egui's own copy there goes into a string inside this
/// process, which nothing else can be pasted from.
fn copy(ctx: &egui::Context, details: String) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let _ = ctx;
        crate::android::copy_text(&details)
    }
    #[cfg(not(target_os = "android"))]
    {
        ctx.copy_text(details);
        Ok(())
    }
}

/// What a run says while it runs, over the canvas.
///
/// Not a modal: a backdrop over the whole window is a thing to draw, and it is
/// the window as it ordinarily is that is being measured. No button either. Any
/// press stops it, because the frames with no interface have nothing to press.
pub fn progress(ctx: &egui::Context, p: &Palette, ed: &Editor) {
    let Some((at, of, config)) = ed.perf.progress() else {
        return;
    };
    egui::Area::new(egui::Id::new("measuring"))
        .order(egui::Order::Foreground)
        .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -48.0))
        .interactable(false)
        .show(ctx, |ui| {
            Frame::NONE
                .fill(p.popover)
                .stroke(Stroke::new(1.0, p.popover_border))
                .corner_radius(metrics::RADIUS)
                .inner_margin(Margin::symmetric(16, 12))
                .show(ui, |ui| {
                    ui.set_width(300.0);
                    ui.spacing_mut().item_spacing.y = 8.0;
                    let what = match config {
                        Some(config) => {
                            format!("Measuring {at} of {of}: {}", config.label())
                        }
                        None => "Finishing".to_owned(),
                    };
                    ui.label(
                        egui::RichText::new(what)
                            .size(text::SMALL)
                            .color(p.text_strong),
                    );
                    let done = if config.is_some() { at - 1 } else { of };
                    widgets::progress_bar(ui, p, Some(done as f32 / of as f32));
                    controls::note(ui, p, "Press anywhere to stop.");
                });
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paneltest::text_of;
    use crate::perf::Config;
    use crate::settings::SettingsTab;
    use crate::theme::ThemeKind;

    /// An editor with the page open and, where asked, a table on it.
    fn editor(with_report: bool) -> Editor {
        let mut ed = Editor::default();
        ed.ui.settings_open = true;
        ed.ui.settings_tab = SettingsTab::Performance;
        let (machine, report) = perf::tests::a_report();
        ed.perf.machine = machine;
        ed.perf.ground = Some(report.ground);
        ed.perf.report = with_report.then_some(report);
        ed
    }

    fn context(p: &Palette) -> egui::Context {
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        crate::theme::apply(&ctx, p);
        ctx
    }

    /// The dialog drawn twice, since a modal is placed by what it was.
    fn drawn(ctx: &egui::Context, ed: &mut Editor, events: Vec<egui::Event>) -> egui::FullOutput {
        // The tablet this was made for, held sideways.
        drawn_in(vec2(1280.0, 800.0), ctx, ed, events)
    }

    fn drawn_in(
        window: egui::Vec2,
        ctx: &egui::Context,
        ed: &mut Editor,
        events: Vec<egui::Event>,
    ) -> egui::FullOutput {
        let p = ed.palette();
        let mut out = None;
        for events in [Vec::new(), events] {
            let input = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, window)),
                events,
                ..Default::default()
            };
            out = Some(ctx.run_ui(input, |ui| {
                crate::settings::dialog(ui, &p, ed, &mut crate::ui::UiActions::default());
            }));
        }
        out.unwrap()
    }

    /// Where a piece of text was drawn, if it was and nothing cut it off.
    fn place(out: &egui::FullOutput, wanted: &str) -> Option<egui::Rect> {
        out.shapes.iter().find_map(|clipped| match &clipped.shape {
            egui::Shape::Text(t) if t.galley.text() == wanted => {
                let rect = t.visual_bounding_rect();
                clipped
                    .clip_rect
                    .expand(1.0)
                    .contains_rect(rect)
                    .then_some(rect)
            }
            _ => None,
        })
    }

    #[test]
    fn the_page_offers_the_measurement_and_says_what_the_machine_is() {
        let mut ed = editor(false);
        let ctx = context(&ed.palette());
        let out = drawn(&ctx, &mut ed, Vec::new());
        let text = text_of(&out.shapes).join("\n");
        for said in [
            "Performance",
            "Mali-G52 MC2, Vulkan",
            "1920 x 1200 pixels, scale 1.50",
            "Measure this device",
        ] {
            assert!(text.contains(said), "{said:?} is not on the page:\n{text}");
        }
        assert!(ed.perf.listening(), "nobody would listen to the chip");
    }

    /// Everything the screenshot is for, on it at once: no scrolling, nothing
    /// cut off, and the buttons under the table rather than past the fold.
    #[test]
    fn a_report_fits_without_scrolling() {
        for window in [vec2(1280.0, 800.0), vec2(800.0, 1280.0)] {
            fits(window);
        }
    }

    fn fits(window: egui::Vec2) {
        let mut ed = editor(true);
        let ctx = context(&ed.palette());
        let out = drawn_in(window, &ctx, &mut ed, Vec::new());
        let report = ed.perf.report.clone().expect("it stays until it is shut");
        for config in Config::ALL {
            assert!(
                place(&out, config.label()).is_some(),
                "{config:?} is not all on the page"
            );
        }
        for said in [
            "Frames a second",
            "GPU ms",
            "Copy details",
            "Close this table",
            report.document.as_str(),
        ] {
            assert!(place(&out, said).is_some(), "{said:?} is not all on it");
        }
        // The figures themselves, each on the line its configuration is and
        // under the heading that says what it is.
        for row in &report.rows {
            let name = place(&out, row.config.label()).unwrap();
            let figures: Vec<(String, f32)> = out
                .shapes
                .iter()
                .filter_map(|c| match &c.shape {
                    egui::Shape::Text(t)
                        if (t.visual_bounding_rect().center().y - name.center().y).abs() < 6.0
                            && t.pos.x > name.right() =>
                    {
                        Some((t.galley.text().to_owned(), t.visual_bounding_rect().right()))
                    }
                    _ => None,
                })
                .collect();
            for (heading, figure) in [
                ("Frames a second", perf::rate(row.per_second)),
                ("CPU ms", perf::ms(row.cpu.median)),
                ("GPU ms", perf::ms(row.gpu.unwrap().median)),
                ("Worst ms", perf::ms(row.total.worst)),
            ] {
                let edge = place(&out, heading).unwrap().right();
                assert!(
                    figures
                        .iter()
                        .any(|(said, right)| *said == figure && (right - edge).abs() < 3.0),
                    "{:?} does not show {figure} under {heading}, at {edge}: {figures:?}",
                    row.config
                );
            }
        }
    }

    fn click(at: egui::Pos2) -> Vec<egui::Event> {
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::default(),
        };
        vec![egui::Event::PointerMoved(at), button(true), button(false)]
    }

    #[test]
    fn the_button_starts_a_run_and_the_dialog_steps_aside_for_it() {
        let mut ed = editor(false);
        let ctx = context(&ed.palette());
        let out = drawn(&ctx, &mut ed, Vec::new());
        let at = place(&out, "Measure this device").unwrap().center();

        // Not with a stroke live, and the page says why.
        ed.interaction = crate::editor::Interaction::Drawing;
        let out = drawn(&ctx, &mut ed, click(at));
        assert!(!ed.perf.running());
        assert!(place(&out, "Finish the stroke first.").is_some());

        ed.interaction = crate::editor::Interaction::Idle;
        drawn(&ctx, &mut ed, click(at));
        assert!(ed.perf.running());
        let out = drawn(&ctx, &mut ed, Vec::new());
        let text = text_of(&out.shapes).join("\n");
        assert!(text.contains("Measuring 1 of 7: As it is"), "{text}");
        assert!(!text.contains("Measure this device"), "the dialog is in it");

        // Stopped, the page is back where it was with a line about it.
        ed.perf.stop(perf::Stop::Pressed);
        let out = drawn(&ctx, &mut ed, Vec::new());
        assert!(place(&out, "Measure this device").is_some());
        assert!(place(&out, perf::Stop::Pressed.sentence()).is_some());
    }

    #[test]
    fn the_details_are_copied_and_the_table_can_be_put_away() {
        let mut ed = editor(true);
        let ctx = context(&ed.palette());
        let out = drawn(&ctx, &mut ed, Vec::new());
        let copy = place(&out, "Copy details").unwrap().center();
        let shut = place(&out, "Close this table").unwrap().center();

        let out = drawn(&ctx, &mut ed, click(copy));
        let copied = out.platform_output.commands.iter().find_map(|c| match c {
            egui::OutputCommand::CopyText(text) => Some(text.clone()),
            _ => None,
        });
        let report = ed.perf.report.as_ref().unwrap();
        assert_eq!(copied, Some(perf::details(&ed.perf.machine, report)));

        drawn(&ctx, &mut ed, click(shut));
        assert!(ed.perf.report.is_none());
    }

    /// Everything of the artist's that a run could have moved, in words.
    fn artists(ed: &Editor) -> String {
        format!(
            "{:?}",
            (
                (&ed.doc, &ed.camera, &ed.layers, &ed.history, &ed.selection),
                (&ed.session, &ed.ui, &ed.brush, &ed.color, &ed.interaction),
                (ed.canvas_pivot, ed.canvas_size, ed.pixels_per_point),
            )
        )
    }

    /// A run changes nothing of the artist's, however far it got and whatever
    /// ended it. Driven as the frame loop drives it, short of the window: the
    /// model asked for each frame's plan, the camera made from it, and the
    /// interface drawn on the frames that have one.
    #[test]
    fn a_run_leaves_the_document_the_history_and_the_view_alone() {
        type End = fn(&mut Editor);
        let ends: [Option<End>; 4] = [
            None,
            Some(|ed| assert!(ed.perf.input(perf::Hand::Down(1)))),
            Some(|ed| assert!(!ed.perf.input(perf::Hand::Leaving))),
            Some(|ed| ed.perf.stop(perf::Stop::Changed)),
        ];
        for end in ends {
            let mut ed = editor(false);
            ed.camera.zoom = 0.37;
            ed.camera.center = glam::Vec2::new(611.0, 97.0);
            ed.session.mark_modified();
            let before = artists(&ed);
            let ctx = context(&ed.palette());

            let mut now = std::time::Instant::now();
            let mut elsewhere = false;
            ed.perf.start();
            while ed.perf.running() {
                let plan = ed.begin_frame(now, (1920, 1200), 1.5);
                if plan.interface {
                    drawn(&ctx, &mut ed, Vec::new());
                }
                let camera = plan.view.camera(
                    &ed.camera,
                    ed.doc.size.as_vec2(),
                    glam::Vec2::new(1920.0, 1200.0),
                );
                elsewhere |= camera.center != ed.camera.center;
                let mut marks = perf::Marks::start(now);
                now += Duration::from_millis(60);
                marks.mark(Phase::Record, now);
                ed.perf.end(marks);
                if let Some(end) = end
                    && elsewhere
                {
                    end(&mut ed);
                }
            }
            assert!(elsewhere, "the canvas never moved, so nothing was tried");
            assert_eq!(ed.perf.report.is_some(), end.is_none());
            assert_eq!(artists(&ed), before);
            assert_eq!(ed.begin_frame(now, (1920, 1200), 1.5), perf::Plan::SHIPPED);
        }
    }

    #[test]
    fn a_run_says_what_document_it_was_about_and_not_what_it_is_called() {
        let mut ed = editor(false);
        ed.camera.zoom = 0.37;
        let mut now = std::time::Instant::now();
        ed.perf.start();
        while ed.perf.running() {
            ed.begin_frame(now, (1920, 1200), 1.5);
            let mut marks = perf::Marks::start(now);
            now += Duration::from_millis(60);
            marks.mark(Phase::Record, now);
            ed.perf.end(marks);
        }
        let size = ed.doc.size;
        assert_eq!(
            ed.perf.report.unwrap().document,
            format!("{} x {}, 1 layer, seen at 37%", size.x, size.y)
        );
    }

    #[test]
    fn a_run_is_refused_while_the_hand_is_doing_something() {
        use crate::editor::Interaction;
        use crate::perf::Busy;
        let mut ed = editor(false);
        assert_eq!(ed.measure_busy(), None);
        // The finger that is on the button, which the interface took.
        ed.touches.insert(3, glam::Vec2::ZERO);
        assert_eq!(ed.measure_busy(), None);
        ed.drawing_touch = Some(3);
        assert_eq!(ed.measure_busy(), Some(Busy::Drawing));
        ed.drawing_touch = None;
        for doing in [
            Interaction::Drawing,
            Interaction::Panning,
            Interaction::Pathing,
        ] {
            ed.interaction = doing;
            assert_eq!(ed.measure_busy(), Some(Busy::Drawing), "{doing:?}");
        }
        ed.interaction = Interaction::Idle;
        assert_eq!(ed.measure_busy(), None);
        ed.brush_resize = Some(crate::editor::BrushResize::new(
            glam::Vec2::ZERO,
            20.0,
            1.0,
            false,
            true,
        ));
        assert_eq!(ed.measure_busy(), Some(Busy::Drawing));
    }

    /// The page and the strip, to be looked at. Writes to `target/performance`.
    #[cfg(debug_assertions)]
    #[test]
    #[ignore = "writes pictures to look at"]
    fn performance_page_preview() {
        let Some(mut stage) = crate::docshot::Stage::new() else {
            eprintln!("no GPU adapter: nothing to draw into. Skipped.");
            return;
        };
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/performance");
        std::fs::create_dir_all(&dir).expect("a directory for them");
        for theme in [ThemeKind::Graphite, ThemeKind::Paper] {
            for what in ["page", "table", "run"] {
                let mut ed = editor(what == "table");
                ed.ui.theme = theme;
                if what == "run" {
                    ed.perf.start();
                }
                let p = ed.palette();
                let shot = stage.shoot(vec2(1280.0, 800.0), 1.5, &p, p.backdrop, |ui| {
                    crate::settings::dialog(ui, &p, &mut ed, &mut crate::ui::UiActions::default());
                });
                let name = format!("performance-{}-{what}.png", theme.id());
                let written = crate::docshot::write_png(&dir.join(name), &shot).expect("write it");
                println!("{}", written.0.display());
            }
        }
    }
}
