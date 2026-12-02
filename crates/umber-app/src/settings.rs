//! The settings dialog, from the design's Settings screen.
//!
//! The design's shape: a modal with a left rail of six tabs — General, Input &
//! pen, Pressure, Themes, Shortcuts, Performance — and one pane at a time on
//! the right. Themes and Shortcuts are the two the design draws in full; the
//! rest it marks as outside the prototype.
//!
//! Here, a tab is live only if there is something behind it that works, and all
//! of them are now. Performance has no controls to tune anything with, because
//! there is nothing to tune: it says what a frame costs on this machine and
//! finds out which part of it is slow. See [`crate::perfpage`].
//!
//! **Pressure and Input & pen are one tab**, and the design's Pressure is the
//! one that goes. Everything there is to set about pressure is three buttons
//! and — under one of them — two sliders, and every one of them is only
//! meaningful against a reading of what the pointer is actually doing: what
//! "Device" is worth depends entirely on whether pen events are arriving at
//! all, and the whole reason to reach for "Speed" is that they are not. Split
//! across two tabs, the answer to "why is my pen painting flat?" lived on one
//! page and the knob for it on another, and a Change button had to carry the
//! reader between them. Together, the source is chosen a few lines above the
//! trace and the strip that show what it did.
//!
//! So Input & pen is the one pane that is not only settings. It reports, live,
//! what is arriving and what the pressure model makes of it — because that is
//! the one thing the machine this is written on cannot answer: nobody working
//! on Umber has a pen, so the two pen fixes it exists to verify shipped
//! unproven. See [`crate::inputlog`].
//!
//! **The dialog is one size on every pane.** [`WIDTH`] by [`HEIGHT`], clamped
//! only to the window, with one vertical scroll area between the pane's header
//! and its footer and never a horizontal one. It used to be sized by whichever
//! page was showing — two panes scrolled and two did not — so moving from
//! Themes to Shortcuts resized the modal and slid the rail out from under the
//! pointer that had just clicked it. Anything added here belongs *inside* that
//! scroll area, and nothing in it may report itself wider than the pane; see
//! the note on [`TextWrapMode`](egui::TextWrapMode) in [`pane`].
//!
//! The page also owns the preferences file. [`show`] runs every frame whether
//! the dialog is open or not, so its first call is where stored settings are
//! read, and the frame after a change is where they are written.

use crate::autosave;
use crate::controls::{self, CapState, Captured, Glyph};
use crate::editor::Editor;
use crate::icons::{self, Icon};
use crate::inputlog;
use crate::prefs;
use crate::shortcuts::{self, Action, Binding};
use crate::tabs::FitModal as _;
use crate::tabs::Notice;
use crate::theme::contrast::{self, Ink};
use crate::theme::{Accent, Palette, ThemeKind, Token, TokenGroup, metrics, text};
use crate::themelib::{self, ThemeLibrary};
use crate::ui::UiActions;
use crate::widgets;
use egui::{Align2, Color32, FontId, Frame, Margin, Rect, Sense, Stroke, vec2};
use std::time::Duration;
use umber_core::input::PressureSource;

/// The panes of the settings dialog, in the design's rail order.
///
/// `Themes` keeps its name because the workspace's default tab names it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    /// Where pressure comes from, and a live reading of the pointer stream to
    /// judge it by. The design's Pressure tab folded into this one — see the
    /// module docs.
    InputAndPen,
    Themes,
    Shortcuts,
    /// What a frame costs on this machine. [`crate::perfpage`]'s.
    Performance,
}

impl SettingsTab {
    /// The rail, in the design's order, with the reason a tab is dead.
    const RAIL: [(SettingsTab, &'static str, &'static str); 5] = [
        (SettingsTab::General, "General", ""),
        (SettingsTab::InputAndPen, "Input & pen", ""),
        (SettingsTab::Themes, "Themes", ""),
        (SettingsTab::Shortcuts, "Shortcuts", ""),
        (SettingsTab::Performance, "Performance", ""),
    ];
}

/// The design's dialog is 1000×640, and it is that size on every pane.
///
/// One size always, not a size per page. A modal that grew when you moved from
/// Themes to Shortcuts moved the rail out from under the pointer, so the tab
/// you had just clicked was no longer where you clicked it — and the pane that
/// happened to be longest silently decided how big the dialog was. What varies
/// is the *content*, and a page longer than the frame scrolls inside it.
///
/// Clamped to the window, because a modal wider than the screen has no way back
/// out of its own corners. That clamp reads the window and never the page, so
/// it cannot reintroduce the thing above.
///
/// These belong in `theme::metrics` with the design's other fixed sizes, beside
/// the brush browser's, which is there for exactly this reason. They are here
/// because this change does not own that file.
const WIDTH: f32 = 1000.0;
const HEIGHT: f32 = 640.0;
/// The design's left rail.
const RAIL_WIDTH: f32 = 190.0;
/// The dialog's corner radius. Shared with the rail, which reaches both left
/// corners and has to round with it.
const CORNER: u8 = 10;

/// Draw the dialog if it is open, and keep the preferences file in step.
pub fn show(root: &mut egui::Ui, p: &Palette, ed: &mut Editor, actions: &mut UiActions) {
    let ctx = root.ctx().clone();

    if prefs::ensure_loaded(&ctx, ed) {
        // The theme is pushed into egui's style *before* the UI runs, so a
        // theme read here does not take effect until the next frame — and under
        // `ControlFlow::Wait` that frame has to be asked for, or the app sits
        // in the default theme until the user happens to move the mouse.
        ctx.request_repaint();
    }
    prefs::flush_if_idle(&ctx, ed);
    dialog(root, p, ed, actions);
}

/// The dialog alone, which is as much of [`show`] as a test may draw: the rest
/// reads and writes the preferences of whoever is running it.
pub(crate) fn dialog(root: &mut egui::Ui, p: &Palette, ed: &mut Editor, actions: &mut UiActions) {
    let ctx = root.ctx().clone();

    // The test strip resolves pointer events through its own copy of the
    // pressure model for as long as it is being dragged, and the drag is ended
    // by a release the strip only hears about while it is on screen. Shutting
    // the dialog or changing tab mid-drag would otherwise leave it resolving
    // every event in the application for the rest of the session.
    if !ed.ui.settings_open || ed.ui.settings_tab != SettingsTab::InputAndPen {
        ed.input.end_probe();
    }
    forget_absent_panes(&ctx, ed.ui.settings_open.then_some(ed.ui.settings_tab));

    if !ed.ui.settings_open {
        // Closing the dialog while a field was listening would otherwise leave
        // the canvas deaf to every shortcut.
        stop_listening(&ctx);
        return;
    }

    // It measures the window as it is without this in front of it, and the
    // dialog comes back by itself with the answer on it.
    if ed.perf.running() {
        crate::perfpage::progress(&ctx, p, ed);
        return;
    }

    let available = ctx.content_rect().size();
    let width = WIDTH.min(available.x - 48.0).max(420.0);
    let height = HEIGHT.min(available.y - 48.0).max(320.0);

    let response = egui::Modal::new(egui::Id::new("settings"))
        .frame(
            Frame::NONE
                .fill(p.window)
                .stroke(Stroke::new(1.0, p.popover_border))
                .corner_radius(CORNER)
                .inner_margin(Margin::ZERO),
        )
        .show_fitted(root.ctx(), |ui| {
            ui.set_width(width);
            ui.set_height(height);

            ui.horizontal_top(|ui| {
                // No gutter between the rail and the pane: the design butts
                // them together with a hairline, which the rail's own fill
                // provides.
                ui.spacing_mut().item_spacing.x = 0.0;
                ui.allocate_ui_with_layout(
                    vec2(RAIL_WIDTH, height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| rail(ui, p, ed),
                );
                ui.allocate_ui_with_layout(
                    vec2(width - RAIL_WIDTH, height),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| pane(ui, p, ed, actions),
                );
            });
        });

    if response.should_close() {
        ed.ui.settings_open = false;
        stop_listening(&ctx);
    }
}

/// Gap between the footer's hairline and the row under it.
const FOOTER_GAP: f32 = 8.0;

/// Height the footer — the hairline, the path and the reset button — claims at
/// the bottom of every pane.
///
/// Named because two places have to agree on it: the pane, which pushes the
/// footer down by whatever is left, and the Shortcuts list, which grows to fill
/// that same space and would otherwise slide underneath it.
///
/// **Added up from its parts rather than estimated**, and that is the fix for a
/// real bug. It was 34 while the footer actually cost 47 — a hairline, two
/// inherited eight-point item gaps, the eight-point gap of its own and a
/// 22-point button — so the pane came out thirteen points taller than the
/// height it had been handed. The rail beside it is exactly that height, the
/// modal grows to the taller of the two, and the result was a left sidebar that
/// stopped short of the bottom of the dialog with the version and licence
/// floating above it. `storage_footer` takes its own vertical spacing to zero
/// so the three parts here are all it costs.
const FOOTER_RESERVE: f32 = 1.0 + FOOTER_GAP + metrics::TEXT_BUTTON;

/// Breathing space between a pane's last control and the footer's hairline.
const LIST_GAP: f32 = 12.0;

/// Gap between the theme cards.
const CARD_GAP: f32 = 12.0;

/// One theme card: the miniature workspace and the name strip under it.
const CARD: [f32; 2] = [150.0, 104.0];

/// Between the theme editor's two columns of tokens.
///
/// Named because the columns are sized from what is left once it has been taken
/// off, and the two figures have to be the same one — see `theme_editor`.
const TOKEN_GAP: f32 = 24.0;

/// The width of a hex field. Wide enough for `#RRGGBB` in the monospace face
/// with room for a caret at the end of it.
///
/// Shared with the Colour panel's readout, so the one place somebody types a
/// colour into a token and the one place they type the paint colour are the
/// same shape. Parked here beside [`inset_field`] for the reason given there.
pub(crate) const HEX_FIELD: f32 = 56.0;

/// The name field in the theme editor's heading.
const NAME_FIELD: f32 = 160.0;

/// A text field dressed as the readout it stands in for.
///
/// A bare `egui::TextEdit` is invisible here: its fill is `extreme_bg_color`,
/// which `theme::apply` sets to `Palette::window`, which is exactly what the
/// theme editor's box is filled with — so the field read as a label and the one
/// editable thing on the page looked like the read-only inspector it replaced.
/// A well of its own, in the same shapes `controls::search_field` uses.
///
/// It belongs in `controls.rs`, beside `search_field`, whose shapes it already
/// borrows — it is parked here only because that file is owned elsewhere while
/// this is written. What must not happen in the meantime is a second dressed
/// field: one copy in the wrong module is a move away from being right, and two
/// copies is the drift this codebase refuses everywhere. So the Colour panel's
/// hex readout calls this one across the module boundary.
///
/// The `id` is the field's own and is stated rather than left to egui's running
/// count of the widgets before it. Two things want that. A caller has to be able
/// to ask whether the field holds the caret *before* it draws it — the Colour
/// panel's readout decides what to put in the buffer on that answer — and an
/// automatic id is not knowable until afterwards. And it was not stable: a field
/// drawn inside this frame came back under a different id on the pass it held
/// the caret, which egui's end-of-pass sweep then read as a widget that had gone
/// and surrendered the focus for. Measured, in `panels`' `Typist` harness.
pub(crate) fn inset_field(
    ui: &mut egui::Ui,
    p: &Palette,
    id: egui::Id,
    buffer: &mut String,
    width: f32,
    font: FontId,
) -> egui::Response {
    let mut response = None;
    Frame::NONE
        .fill(p.control)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(metrics::RADIUS)
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            response = Some(
                ui.add(
                    egui::TextEdit::singleline(buffer)
                        .id(id)
                        .frame(egui::Frame::NONE)
                        .desired_width(width)
                        .font(font)
                        .text_color(p.text_strong),
                ),
            );
        });
    response.expect("a frame always runs its body")
}

/// The design's left rail: title, tabs, then the version at the foot.
fn rail(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    Frame::NONE
        .fill(p.chrome)
        // The rail is the full height of the dialog and runs into both left
        // corners, so it has to carry the dialog's own radius there. A square
        // fill under a rounded frame does not get clipped by it — it paints
        // over the corner, and the chrome pokes out past the border.
        .corner_radius(egui::CornerRadius {
            nw: CORNER,
            sw: CORNER,
            ne: 0,
            se: 0,
        })
        .inner_margin(Margin::symmetric(8, 16))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            ui.spacing_mut().item_spacing.y = 2.0;

            ui.horizontal(|ui| {
                ui.add_space(10.0);
                ui.label(
                    egui::RichText::new("Settings")
                        .size(text::HEADING)
                        .color(p.text_strong)
                        .strong(),
                );
            });
            ui.add_space(12.0);

            for (tab, label, disabled_reason) in SettingsTab::RAIL {
                let live = disabled_reason.is_empty();
                if controls::sidebar_tab(ui, p, label, ed.ui.settings_tab == tab, live, {
                    disabled_reason
                })
                .clicked()
                {
                    ed.ui.settings_tab = tab;
                    stop_listening(ui.ctx());
                }
            }

            // Push the version note to the foot of the rail, as the design has
            // it. `allocate_space` rather than a spacer widget so it takes
            // exactly whatever is left.
            let left = (ui.available_height() - 20.0).max(0.0);
            ui.allocate_space(vec2(0.0, left));
            ui.horizontal(|ui| {
                ui.add_space(10.0);
                ui.label(
                    // A middle dot, which the workspace title and the tab strip
                    // both already prove Archivo carries. It used to be an em
                    // dash; nothing the interface draws uses one now.
                    egui::RichText::new(format!("v{} · GPL-3.0", env!("CARGO_PKG_VERSION")))
                        .size(10.0)
                        .color(p.text_dim.gamma_multiply(0.7)),
                );
            });
        });
}

/// A pane's own padding, inside the column the dialog hands it.
///
/// Named because the footer's reserve is measured against the width that is
/// left *after* it, and a test taking the bare column would be measuring in
/// fifty-six points the footer does not have.
const PANE_MARGIN: i8 = 28;

fn pane(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor, actions: &mut UiActions) {
    Frame::NONE
        .inner_margin(Margin::symmetric(PANE_MARGIN, 24))
        .show(ui, |ui| {
            ui.set_min_height(ui.available_height());
            ui.spacing_mut().item_spacing.y = 8.0;

            pane_header(ui, p, ed);
            ui.add_space(10.0);

            // The one scroll area in the dialog, and the whole of how the frame
            // stays one size. `auto_shrink([false, false])` makes it claim the
            // space it was given whatever is in it, so a short pane does not
            // shrink the dialog and a long one does not stretch it; and because
            // it is `vertical`, content wider than the viewport is clipped
            // rather than growing a horizontal bar. Every pane used to decide
            // its own answer to this — two of them scrolled and two did not,
            // which is exactly why the dialog changed size as you moved between
            // them.
            let body = (ui.available_height() - FOOTER_RESERVE - LIST_GAP).max(0.0);
            egui::ScrollArea::vertical()
                // A scroll position per pane. One shared position would carry
                // the Shortcuts list's offset onto General, which is short
                // enough to be left showing nothing.
                .id_salt(("settings-pane", pane_id(ed.ui.settings_tab)))
                .max_height(body)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    // The trap this dialog kept falling into: an egui label in a
                    // *horizontal* layout defaults to `TextWrapMode::Extend`, so
                    // a long one does not run onto a second line — it makes its
                    // row wider, and with it the pane, and with it the window.
                    // `set_max_width` does not help, because an extending label
                    // overruns the ui it is in. Wrapping is the fix at the
                    // source; the clip above is what makes a page that still
                    // overruns cost a truncated word rather than the dialog's
                    // size.
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
                    ui.spacing_mut().item_spacing.y = 8.0;

                    match ed.ui.settings_tab {
                        SettingsTab::General => general_pane(ui, p, ed, actions),
                        SettingsTab::InputAndPen => input_pane(ui, p, ed),
                        SettingsTab::Themes => themes_pane(ui, p, ed),
                        SettingsTab::Shortcuts => shortcuts_pane(ui, p, ed),
                        SettingsTab::Performance => crate::perfpage::pane(ui, p, ed),
                    }
                });

            // The footer goes in the bottom `FOOTER_RESERVE` points of whatever
            // is left, and the pane consumes *exactly* what it was handed. It
            // used to `allocate_space` a gap and then let the footer size
            // itself, which came out thirteen points over — and since the rail
            // is exactly the dialog's height, the modal grew to the taller of
            // the two and the rail stopped short of the bottom. The spacing is
            // taken to zero first because an item gap between the last two
            // widgets is the sort of thing that puts an exact figure out by
            // eight; `new_child` does not advance this `Ui`, so the footer
            // cannot grow it whatever ends up in it.
            ui.spacing_mut().item_spacing.y = 0.0;
            let rest = (ui.available_height()).max(0.0);
            let (region, _) =
                ui.allocate_exact_size(vec2(ui.available_width(), rest), Sense::hover());
            let mut footer = ui.new_child(
                egui::UiBuilder::new()
                    .max_rect(Rect::from_min_size(
                        egui::pos2(region.left(), region.bottom() - FOOTER_RESERVE),
                        vec2(region.width(), FOOTER_RESERVE),
                    ))
                    .layout(egui::Layout::top_down(egui::Align::Min)),
            );
            storage_footer(&mut footer, p, ed);
        });
}

/// A stable name for a pane, so its scroll position is its own.
fn pane_id(tab: SettingsTab) -> &'static str {
    match tab {
        SettingsTab::General => "general",
        SettingsTab::InputAndPen => "input",
        SettingsTab::Themes => "themes",
        SettingsTab::Shortcuts => "shortcuts",
        SettingsTab::Performance => "performance",
    }
}

/// The pane's title, what it is for, and the way out.
///
/// Above the scroll area rather than inside it: the close mark is the only one
/// on the dialog and must not be scrollable away.
fn pane_header(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    ui.horizontal(|ui| {
        let (title, blurb) = match ed.ui.settings_tab {
            SettingsTab::General => (
                "General",
                "How the workspace itself behaves, before any document is open.",
            ),
            SettingsTab::InputAndPen => (
                "Input & pen",
                "Where a stroke's pressure comes from, and a live reading of what \
                 the window system is sending to judge it by.",
            ),
            SettingsTab::Themes => (
                "Themes",
                "The interface should disappear behind your work. Pick a theme.",
            ),
            SettingsTab::Shortcuts => (
                "Shortcuts",
                "Click any binding to rebind it. Conflicts are flagged, never \
                 silently dropped.",
            ),
            SettingsTab::Performance => (
                "Performance",
                "What this device is, and how long it takes to draw.",
            ),
        };
        // Bounded, and told to wrap. A blurb is the longest run of text above
        // the fold, and a label in this horizontal layout would otherwise
        // extend — pushing the close mark off the edge on a narrow window and
        // widening the dialog on any other. `CLOSE_RESERVE` is what the mark
        // and its gap take.
        const CLOSE_RESERVE: f32 = 30.0;
        let text_width = (ui.available_width() - CLOSE_RESERVE).max(80.0);
        ui.vertical(|ui| {
            ui.set_max_width(text_width);
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.label(
                egui::RichText::new(title)
                    .size(15.0)
                    .color(p.text_strong)
                    .strong(),
            );
            controls::note(ui, p, blurb);
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::TOP), |ui| {
            let (rect, close) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::click());
            icons::draw(
                ui.painter(),
                rect,
                Icon::Close,
                if close.hovered() {
                    p.text_strong
                } else {
                    p.text_dim
                },
            );
            if close.clicked() {
                ed.ui.settings_open = false;
            }
        });
    });
}

// ---------------------------------------------------------------------------
// General
// ---------------------------------------------------------------------------

fn general_pane(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor, actions: &mut UiActions) {
    controls::section(ui, p, "Interface");
    ui.scope(|ui| {
        ui.set_max_width(320.0);
        // egui's zoom factor is the single source of truth for this; keeping a
        // second copy alongside it is how the two end up disagreeing.
        let mut scale = ui.ctx().zoom_factor();
        if widgets::number_row(ui, p, &mut scale, scale_row()) {
            ui.ctx().set_zoom_factor(scale);
            prefs::mark_dirty();
        }
    });
    controls::note(
        ui,
        p,
        "Scales the panels and the type. The canvas is unaffected: brush sizes \
         are in document pixels, so painting looks the same at any scale.",
    );

    ui.add_space(16.0);
    controls::section(ui, p, "Start-up");
    controls::row(ui, p, "Show the splash screen", |ui| {
        // There *is* a splash, so the old wording here — "there is no splash to
        // skip" — was untrue. It is a progress overlay painted from the CPU
        // while the graphics driver starts, which is the only thing on screen
        // at that point; switching it off would leave an empty window instead.
        let _ = controls::text_button(ui, p, "Always", false, false).on_hover_text(
            "The splash is the start-up progress overlay, and it is only up while \
             the GPU is being set up. Turning it off would leave a blank window \
             for exactly as long, so there is nothing to switch.",
        );
    });

    ui.add_space(16.0);
    resize_section(ui, p, ed);

    ui.add_space(8.0);
    // The one control in Umber that governs a request leaving the machine, so
    // it is a live switch rather than a note — and it sits in General beside
    // the other "how the workspace behaves before a document is open" settings
    // rather than getting a pane of its own, which the design does not have.
    let mut check = ed.updates.check_on_startup;
    controls::row(ui, p, "Check for updates on start-up", |ui| {
        if widgets::toggle(ui, p, &mut check).clicked() {
            ed.updates.check_on_startup = check;
            // Changing this is also an answer to the first-run notice: somebody
            // who has found the switch has plainly been told.
            ed.updates.notice_seen = true;
            prefs::mark_dirty();
        }
    });
    controls::note(
        ui,
        p,
        "Asks GitHub which release is newest, once, when Umber starts. The \
         request carries nothing about you or your work.\n\nUmber does not \
         sign its releases. A download is checked against the size GitHub \
         reports and nothing stronger. Help, About has the details and a \
         button to check on demand.",
    );

    ui.add_space(16.0);
    controls::section(ui, p, "Documents");
    // The one setting that trades file size for a feature, so it is a switch
    // rather than a policy, and the note states the trade in megabytes rather
    // than in adverbs.
    let mut history = ed.ui.save_history;
    controls::row(ui, p, "Save the undo history in the document", |ui| {
        if widgets::toggle(ui, p, &mut history).clicked() {
            ed.ui.save_history = history;
            prefs::mark_dirty();
        }
    });
    controls::note(
        ui,
        p,
        "Lets a document be undone after it has been closed and reopened. The \
         history goes in as private entries other applications ignore, so the \
         file is still an ordinary OpenRaster.\n\nThe newest edits are kept, \
         up to 32 MB of them. A sketching session is well under a megabyte of \
         that; an hour of full-canvas painting reaches the limit and its \
         oldest strokes are dropped.\n\nSwitching this off makes saving \
         quicker and the file smaller, and costs only the history.",
    );

    ui.add_space(16.0);
    // Android's picker answers with files and never with a folder to read.
    if cfg!(not(target_os = "android")) {
        fonts_section(ui, p, ed);
    }

    ui.add_space(16.0);
    undo_section(ui, p, ed);

    ui.add_space(16.0);
    autosave_section(ui, p, ed, actions);
}

/// The two ways the Alt brush-size drag can be spelled differently.
///
/// Both are preferences rather than fixed policy because both are a matter of
/// which hand is holding the pointer: a pen hovering in range with Alt held
/// resizing the brush is the complaint one of them answers, and whether a
/// drag "pushes the rim" or "spends distance on a doubling" is a habit
/// brought from another application. Both ship off, so the drag every build
/// before them made is what a fresh install gets. The decisions live on
/// `BrushResize`; these are only its switches.
fn resize_section(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    controls::section(ui, p, "Brush size drag");
    let mut needs_press = ed.ui.resize_needs_press;
    controls::row(ui, p, "Resize only while pressed", |ui| {
        if widgets::toggle(ui, p, &mut needs_press).clicked() {
            ed.ui.resize_needs_press = needs_press;
            prefs::mark_dirty();
        }
    });
    controls::note(
        ui,
        p,
        "Holding Alt shows the circle under the pointer but changes nothing \
         until the pen or the mouse button is down. A tap without moving still \
         picks a colour. With this on, Alt-dragging the mouse resizes rather \
         than picking.",
    );
    ui.add_space(4.0);
    let mut from_edge = ed.ui.resize_from_edge;
    controls::row(ui, p, "Start at the circle's edge", |ui| {
        if widgets::toggle(ui, p, &mut from_edge).clicked() {
            ed.ui.resize_from_edge = from_edge;
            prefs::mark_dirty();
        }
    });
    controls::note(
        ui,
        p,
        "The pointer begins on the circle's edge and drags it. The brush ends \
         up exactly as big as the circle you leave on the screen. Off, the \
         pointer begins at the centre and the size doubles every hundred \
         pixels to the right or up.",
    );
}

/// Where the Text module looks for faces.
///
/// One folder and no list. Umber already reads every font installed on this
/// machine — see `umber_core::fonts` for why that is the feature rather than a
/// bundle — and this is the third source: a directory somebody keeps their own
/// faces in, for a foundry licence or a work library. Umber **reads** it and
/// copies nothing out of it, which the note says, because the moment it copied
/// a face it would be redistributing one inside somebody's own documents
/// folder.
///
/// The dialog blocks, which is what an explicit click may do; nothing on the
/// drawing path reaches it. Changing the folder goes through
/// [`prefs::set_font_folder`], which also throws the scan away — a library
/// still holding the old folder's faces would offer faces the artist has just
/// pointed Umber away from.
fn fonts_section(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    controls::section(ui, p, "Fonts");
    let current = ed
        .font_folder
        .as_ref()
        .map(|f| f.display().to_string())
        .unwrap_or_else(|| "None".to_string());
    controls::row(ui, p, "Extra font folder", |ui| {
        if ed.font_folder.is_some()
            && controls::text_button(ui, p, "Clear", false, true)
                .on_hover_text("Go back to this machine's own font directories alone")
                .clicked()
        {
            prefs::set_font_folder(ed, None);
            prefs::mark_dirty();
        }
        if controls::text_button(ui, p, "Choose…", false, true)
            .on_hover_text("Pick a directory of fonts to read beside the machine's own")
            .clicked()
            && let Some(folder) = crate::filedialog::pick_folder("Choose a folder of fonts")
        {
            prefs::set_font_folder(ed, Some(folder));
            prefs::mark_dirty();
        }
    });
    controls::note(
        ui,
        p,
        &format!(
            "Currently: {current}.\n\nEvery font installed on this machine is already \
             offered in the Text panel. This is for a folder of your own beside \
             them, such as a foundry licence or a work library. Umber reads it and \
             copies nothing out of it.\n\nTrueType and OpenType are read: .ttf, \
             .otf, .ttc and .otc. Web fonts are not."
        ),
    );
}

/// The Interface scale control's shape: a factor shown as a percentage, landing
/// on each 25%, handed back only when the drag ends.
///
/// Split out so the tests drive the control the dialog actually draws rather
/// than a copy of its numbers — the same reason [`crate::colorpicker`]'s angle
/// row is its own function.
///
/// Every figure anybody actually asks for here is on a quarter: 100% back to
/// where it started, 125% and 150% on a high-density screen. Landing on one by
/// dragging a rail 320 px wide across a range of 1.25 is a matter of luck, so
/// the rail snaps to each 25% and the figure beside it can be typed — somebody
/// who wants exactly 125% types 125.
pub(crate) fn scale_row() -> widgets::NumberRow<'static> {
    widgets::NumberRow {
        label: "Interface scale",
        range: prefs::MIN_SCALE..=prefs::MAX_SCALE,
        snap: 0.25,
        // The value is egui's zoom factor, a factor around 1; the readout is
        // the percentage everybody states a scale in.
        per_unit: 100.0,
        suffix: "%",
        decimals: 0,
        // The one deferred row in the application. This one is drawn inside the
        // thing it scales, so applying it per frame moves the track out from
        // under the pointer and the knob runs away from the hand holding it. A
        // *typed* figure is applied at once either way — the pointer is nowhere
        // near the track, so there is nothing to run away from.
        deferred: true,
    }
}

/// How much memory one document's undo history may hold.
///
/// A section of its own rather than a line under Documents: the setting above
/// is about what goes in a *file*, and this is about what a running session
/// holds. They are both "the undo history" and they trade different things.
///
/// **This row is not a [`widgets::number_row`], and the blocker is the unit
/// rather than the rail.** Three things were in the way and only the third is
/// load-bearing, which is worth saying because the first two invite the wrong
/// fix:
///
/// - *The rail is linear.* True, and one field away from not being: `slider_row`
///   already takes `log`, and `drag_track`, `to_t` and `Span` all carry it —
///   `number_row` simply passes the literal `false`. So "linear by construction"
///   would be an overstatement.
/// - *The rungs are doublings.* [`widgets::NumberRow::snap`] lands on multiples
///   of a number, so it could not produce them even on a logarithmic rail; a
///   snap would have to become a *ratio* under `log`. Also fixable.
/// - **The unit changes with the magnitude, and that one `NumberRow` cannot
///   express at all.** Its readout is `value * per_unit` at fixed `decimals`
///   with a fixed `suffix`, and this row must say "512 MB" at one end and
///   "32 GB" at the other. That is deliberate rather than a gap:
///   `NumberRow::parse`'s exact-inverse property holds "by construction rather
///   than by agreement: one scale and one suffix serve both directions".
///
/// So the trade this row makes is a **structural** guarantee for a **tested**
/// one — `a_budget_typed_back_is_the_budget_that_was_shown` does the work
/// `NumberRow` gets for free from having one arithmetic. That is the sentence
/// the next person needs, and it is the reason to be wary of adding a third
/// magnitude-dependent readout without solving it properly.
///
/// What is shared is the *dressing*, [`inset_field`]. What is **not** shared and
/// should be is the caret-and-buffer machine: [`budget_field`] is about
/// twenty-eight lines of `widgets::number_field` copied, and the copy has
/// already diverged — the "apply only what was typed" gate lives here and not
/// there. Lifting that machine out of `number_field`, units-agnostic, would
/// leave this row ten lines and put the gate in one place; it is a `widgets`
/// change and is recorded rather than made.
fn undo_section(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    controls::section(ui, p, "Undo memory");

    // Whatever the history is actually holding itself to, which is not
    // necessarily a rung: a figure hand-edited into the preferences file, or
    // typed into the field below, is honoured rather than snapped.
    let held = (ed.history.budget_bytes() / (1024 * 1024)) as u32;
    // Two slots rather than one, because the precedence between them is a rule
    // and a shared accumulator makes it whichever writer happens to run second.
    let mut typed = None;
    let mut railed = None;

    ui.scope(|ui| {
        ui.set_max_width(320.0);

        // The header: the name on the left and the figure on the right, at a
        // rail's height rather than a line of text's, because a caret needs
        // somewhere to stand. `number_row`'s own geometry, for the row it would
        // be if the rungs were multiples of one number.
        let width = ui.available_width().max(widgets::MIN_TRACK);
        let (header, _) = ui.allocate_exact_size(vec2(width, BUDGET_LINE), Sense::hover());
        ui.painter().text(
            header.left_center(),
            Align2::LEFT_CENTER,
            "Keep up to",
            FontId::proportional(text::SMALL),
            p.text_dim,
        );
        typed = budget_field(ui, p, header, held);

        // The rail. `slider_row` is the settings page's rail and draws its own
        // header, which this row has already drawn — hence the empty label and
        // the empty readout. Nothing in `widgets` exposes that rail alone at
        // this size; `bare_slider` is the layer list's knobless one, and the
        // cost of borrowing this one is a blank strip where its header would
        // have gone. Lifting the rail out of `slider_row` and `number_row`,
        // which state it twice already, is the fix and it lives in `widgets`.
        //
        // The position is continuous in ladder space, so the knob sits where a
        // typed figure actually is rather than at the rung nearest it, and a
        // drag lands on a rung because the answer is rounded back to one.
        let mut position = budget_position(held);
        if widgets::slider_row(ui, p, "", &mut position, 0.0..=last_rung(), false, |_| {
            String::new()
        }) {
            railed = Some(
                prefs::UNDO_BUDGET_LADDER[ladder_index(position, prefs::UNDO_BUDGET_LADDER.len())],
            );
        }
    });

    // A typed figure wins over the rail on the frame it lands, because the click
    // that puts the pointer on the rail is the same click that blurs the field:
    // taking the rail's answer would discard what was typed, in the one gesture
    // where the two arrive together. A second click on the rail does what it
    // says.
    if let Some(megabytes) = typed.or(railed)
        && megabytes != held
    {
        // The one door, so the document being edited, the ones parked in other
        // tabs and the one opened next cannot end up on different limits — see
        // `set_undo_budget`.
        prefs::set_undo_budget(ed, megabytes);
        prefs::mark_dirty();
    }

    controls::note(
        ui,
        p,
        &format!(
            "Per document, not per session: four tabs at 1 GB each is four \
             gigabytes of memory.\n\nThe rail lands on doublings. Click the \
             figure to type anything between {} and {}.\n\nHow many steps that \
             buys depends on the canvas, because an entry holds the whole \
             rectangle a stroke covered. A sketch gets hundreds; on a very \
             large canvas a few broad strokes fill any figure offered here and \
             the oldest are dropped.\n\nMore costs memory the rest of the \
             machine cannot then use, less costs how far back you can go. The \
             History panel says when it has started dropping edits.",
            budget_label(prefs::MIN_UNDO_BUDGET_MB),
            budget_label(prefs::MAX_UNDO_BUDGET_MB),
        ),
    );
}

/// The width of the budget field, in points.
///
/// Sized for the longest thing typed into it rather than the longest thing shown
/// in it: the readout is at most "32 GB", and somebody may well type "32768".
const BUDGET_FIELD: f32 = 48.0;

/// The height of the line the label and the figure share.
///
/// **Not `metrics::SLIDER_ROW`, and that was measured rather than eyeballed.**
/// The field is drawn into this line through a child ui, and **a child ui
/// allocates nothing in its parent** — so a field taller than its slot paints
/// over whatever is under it instead of pushing anything down, which is a defect
/// no layout test in this file can see and which nobody here can look at.
/// `inset_field` is a bordered well with a margin of its own where
/// `widgets::number_field` is a bare `TextEdit` at `Margin::ZERO`, and at
/// `text::TINY` it comes to **18.22 points** against `SLIDER_ROW`'s 16. So the
/// line is 20, which is that with room for a face whose metrics differ, and
/// `the_budget_field_fits_the_line_it_is_drawn_into` fails the build if it ever
/// stops being enough.
const BUDGET_LINE: f32 = 20.0;

/// Abandon whatever a pane that is **not in front** was part way through.
///
/// One gate over every pane rather than an `if` beside each, because these are
/// the same rule twice already and the third field this dialog grows would need
/// a third `if` with nothing forcing it — the "forgotten at the sixth call site"
/// failure, written out in advance. `showing` is `None` when the dialog is shut,
/// which forgets everything.
///
/// The rule itself: **Escape is not a blur inside this modal.** `egui::TextEdit`
/// handles no `Key::Escape` at all and `egui::Modal` consumes it to close the
/// dialog, so a pane walked away from is simply never drawn again, `lost_focus`
/// is never observed, and anything half typed sits in its buffer to be applied
/// by the *next* blur — a rename or a budget nobody asked for, minutes later,
/// from a field they thought they had cancelled. Two things already depended on
/// it and both were bugs; the Themes pane's "Delete?" staying armed across a
/// walk to Shortcuts and back is the third.
///
/// The pressure probe answers to the same rule and is **not** here, because
/// ending it needs `Editor` rather than the context. It stays beside its own
/// reason in [`show`].
fn forget_absent_panes(ctx: &egui::Context, showing: Option<SettingsTab>) {
    if showing != Some(SettingsTab::Themes) {
        forget_themes_edit(ctx);
    }
    if showing != Some(SettingsTab::General) {
        forget_budget_edit(ctx);
    }
}

/// Where the buffer of a budget being typed lives.
///
/// In egui's temporary store rather than on `Editor`, for [`number_row`]'s
/// reason: the caller reads its copy back out of the thing being set, so a
/// caller-held buffer would be overwritten by the value it is trying to change.
///
/// [`number_row`]: widgets::number_row
fn budget_buffer_id() -> egui::Id {
    egui::Id::new("settings-undo-budget-typing")
}

/// Abandon a half-typed budget.
///
/// The same rule, for the same reason, as [`forget_themes_edit`]: **Escape is
/// not a blur here.** `egui::TextEdit` handles no `Key::Escape` and
/// `egui::Modal` consumes it to shut the dialog, so a field abandoned that way
/// is simply never drawn again, `lost_focus` is never observed, and a buffer
/// left behind would be applied by the *next* blur — a budget nobody asked for,
/// set minutes later, from digits they thought they had cancelled.
fn forget_budget_edit(ctx: &egui::Context) {
    ctx.data_mut(|d| d.remove::<String>(budget_buffer_id()));
}

/// The figure at the right of the undo budget's header, as a field.
///
/// Returns megabytes on the one frame something is committed — Enter, or the
/// focus going elsewhere — and `None` on every other frame, including the frame
/// Escape is pressed. It is [`widgets::number_row`]'s `number_field` in shape
/// and deliberately so: that shape is what the recorded defect taught, and the
/// two rules it encodes are that a field applies **what was typed** rather than
/// what its buffer happens to hold, and that a buffer only exists while somebody
/// is actually editing.
///
/// The unit is the one the readout was showing, and the field **opens on the
/// readout including its unit** so that it is on screen while somebody types
/// over it. Selecting "8 GB" and typing "16" means sixteen gigabytes; selecting
/// "512 MB" and typing "256" means two hundred and fifty-six megabytes; and a
/// unit written out wins over both. The tooltip says so as well, but the cue
/// that matters is the one in the field: a bare figure is otherwise ambiguous in
/// exactly the direction that costs a gigabyte.
fn budget_field(ui: &mut egui::Ui, p: &Palette, header: Rect, held: u32) -> Option<u32> {
    let field_id = egui::Id::new("settings-undo-budget-field");
    let buffer_id = budget_buffer_id();

    let buffer: Option<String> = ui.ctx().data(|d| d.get_temp(buffer_id));
    let editing = buffer.is_some();
    let mut text = buffer.unwrap_or_else(|| budget_label(held));

    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(header)
            .layout(egui::Layout::right_to_left(egui::Align::Center)),
    );
    let field = inset_field(
        &mut child,
        p,
        field_id,
        &mut text,
        BUDGET_FIELD,
        FontId::monospace(text::TINY),
    )
    .on_hover_text(
        "Type a figure in the unit shown, or name the unit: 512 MB, 8 GB. \
         The rail below lands on doublings.",
    );

    if field.gained_focus() {
        // Whole and selected, so the first keystroke replaces it — which is what
        // somebody who clicked a number and typed "16" meant.
        //
        // **With the unit, unlike `widgets::number_field`, and that difference
        // is the whole of why.** There the unit is fixed by the `NumberRow`, so
        // dropping the suffix costs nothing and saves a deletion. Here it is a
        // function of the value, and it is the only thing on screen saying which
        // unit a bare figure will be read in. Opening "1 GB" as "1" and typing
        // "512" meaning megabytes gave 512 GB, clamped to the 32 GB ceiling: a
        // thirty-two-fold miss on a memory setting, from the control whose job
        // is to say what it set.
        text = budget_label(held);
        let mut state = egui::TextEdit::load_state(child.ctx(), field_id).unwrap_or_default();
        state
            .cursor
            .set_char_range(Some(egui::text::CCursorRange::two(
                egui::text::CCursor::default(),
                egui::text::CCursor::new(text.chars().count()),
            )));
        state.store(child.ctx(), field_id);
    }

    if field.has_focus() {
        child.ctx().data_mut(|d| d.insert_temp(buffer_id, text));
        return None;
    }
    // No buffer means nobody was typing, so there is nothing to apply: a frame
    // in which the field merely sat there must not write the value back.
    if !editing {
        return None;
    }
    child.ctx().data_mut(|d| d.remove::<String>(buffer_id));
    if child.input(|i| i.key_pressed(egui::Key::Escape)) {
        return None;
    }
    committed_budget(&text, held)
}

/// What a budget field's buffer means when the caret leaves it, or `None` where
/// it means nothing and the figure is left exactly as it was.
///
/// A pure function for the reason `widgets::track_value` is one: the decision is
/// testable and the `egui::Response` around it is not, so a rule buried in one
/// is a rule nobody checks.
///
/// **A buffer nobody typed into is not a figure, and re-applying it is not the
/// identity.** `budget_bare` says a gigabyte figure to one decimal place, so a
/// budget of 1100 MB opens the field on "1.1" — and reading that back is 1126.
/// Clicking into the readout and out again would therefore move the setting, on
/// a control whose whole job is to say what it set. That is the hex readout's
/// recorded defect in different clothes, and the remedy is the same one: gate
/// the write on somebody having actually typed. The label is accepted as well as
/// the bare figure, so a blur that lands before the field has been opened on the
/// bare form is silent too.
fn committed_budget(text: &str, held: u32) -> Option<u32> {
    let typed = text.trim();
    if typed == budget_bare(held) || typed == budget_label(held) {
        return None;
    }
    parse_budget(typed, held >= GIGABYTE)
}

/// Where the readout stops counting in megabytes and starts counting in
/// gigabytes.
const GIGABYTE: u32 = 1024;

/// The far end of the budget rail, which is the last rung's own position.
///
/// Named because the rail's span and [`budget_position`]'s clamp are the same
/// number and would otherwise be written twice.
fn last_rung() -> f32 {
    (prefs::UNDO_BUDGET_LADDER.len() - 1) as f32
}

/// A budget as a position along the ladder, whole numbers being the rungs.
///
/// This is `log2` and not a search because [`prefs::UNDO_BUDGET_LADDER`] is
/// doublings from [`prefs::MIN_UNDO_BUDGET_MB`] up;
/// `the_undo_budget_ladder_is_doublings_from_the_floor` is what holds the two
/// together, since nothing about the constant's *type* says so.
fn budget_position(megabytes: u32) -> f32 {
    let ratio = megabytes.max(1) as f32 / prefs::MIN_UNDO_BUDGET_MB as f32;
    ratio.log2().clamp(0.0, last_rung())
}

/// A budget with nothing after it, in whichever unit [`budget_label`] would use.
fn budget_bare(megabytes: u32) -> String {
    if megabytes < GIGABYTE {
        return megabytes.to_string();
    }
    let gb = megabytes as f32 / GIGABYTE as f32;
    if (gb - gb.round()).abs() < 0.01 {
        format!("{}", gb.round() as u32)
    } else {
        format!("{gb:.1}")
    }
}

/// A budget as the dialog says it: megabytes up to a gigabyte, then gigabytes.
fn budget_label(megabytes: u32) -> String {
    let unit = if megabytes < GIGABYTE { "MB" } else { "GB" };
    format!("{} {unit}", budget_bare(megabytes))
}

/// What a typed budget means, in megabytes, or `None` where it means nothing at
/// all — in which case the figure is left exactly as it was.
///
/// The inverse of [`budget_label`] and [`budget_bare`] together: a unit written
/// out is taken, and a bare figure is read in `bare_is_gb`'s unit, which is the
/// one the readout was showing when the field was opened.
///
/// **Out of range is clamped rather than refused**, which is `parse_u32`'s rule
/// in the preferences reader and the right one here for the same reason:
/// somebody who types 999999 is asking for the largest budget Umber offers, not
/// for the control to do nothing.
fn parse_budget(text: &str, bare_is_gb: bool) -> Option<u32> {
    let lower = text.trim().to_ascii_lowercase();
    let (figure, in_gb) = if let Some(rest) = lower.strip_suffix("gb") {
        (rest, true)
    } else if let Some(rest) = lower.strip_suffix("mb") {
        (rest, false)
    } else if let Some(rest) = lower.strip_suffix('g') {
        (rest, true)
    } else if let Some(rest) = lower.strip_suffix('m') {
        (rest, false)
    } else {
        (lower.as_str(), bare_is_gb)
    };
    let typed: f32 = figure.trim().parse().ok()?;
    if !typed.is_finite() || typed < 0.0 {
        return None;
    }
    let megabytes = if in_gb {
        typed * GIGABYTE as f32
    } else {
        typed
    };
    // A float-to-integer cast saturates in Rust, so a figure past `i64` lands on
    // its end rather than wrapping to something small.
    Some((megabytes.round() as i64).clamp(
        prefs::MIN_UNDO_BUDGET_MB as i64,
        prefs::MAX_UNDO_BUDGET_MB as i64,
    ) as u32)
}

/// Autosave: whether, how often, how long the internal copies are kept, and the
/// way to go and look at them.
fn autosave_section(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor, actions: &mut UiActions) {
    controls::section(ui, p, "Autosave");

    let mut on = ed.autosave.enabled;
    controls::row(ui, p, "Save open documents automatically", |ui| {
        if widgets::toggle(ui, p, &mut on).clicked() {
            ed.autosave.enabled = on;
            prefs::mark_dirty();
        }
    });
    controls::note(
        ui,
        p,
        "Waits for a gap between strokes, so it never interrupts one. “Every \
         five minutes” means at the first quiet moment after five \
         minutes.\n\nA document you have saved somewhere is written back to \
         that file, replacing it without asking. One you have never saved goes \
         only to Umber's own folder.",
    );

    if !on {
        return;
    }

    ui.add_space(8.0);
    ui.scope(|ui| {
        ui.set_max_width(320.0);
        let mut minutes = (ed.autosave.interval.as_secs() / 60).max(1) as f32;
        if widgets::slider_row(
            ui,
            p,
            "How often",
            &mut minutes,
            autosave::MIN_INTERVAL_MINUTES as f32..=autosave::MAX_INTERVAL_MINUTES as f32,
            true,
            |v| {
                let m = v.round() as u32;
                if m == 1 {
                    "every minute".to_string()
                } else {
                    format!("every {m} minutes")
                }
            },
        ) {
            ed.autosave.interval = Duration::from_secs(minutes.round().max(1.0) as u64 * 60);
            prefs::mark_dirty();
        }

        ui.add_space(8.0);
        // A ladder rather than a free slider: the useful answers are a handful
        // of round durations, and nobody wants to land on exactly 30 days by
        // dragging. The preferences file still takes any number of hours.
        let hours = ed
            .autosave
            .expiry
            .map(|d| (d.as_secs() / 3600) as u32)
            .unwrap_or(0);
        let nearest = autosave::EXPIRY_LADDER
            .iter()
            .enumerate()
            .min_by_key(|(_, h)| h.abs_diff(hours))
            .map(|(i, _)| i)
            .unwrap_or(0);
        let mut step = nearest as f32;
        if widgets::slider_row(
            ui,
            p,
            "Keep Umber's own copies for",
            &mut step,
            0.0..=(autosave::EXPIRY_LADDER.len() - 1) as f32,
            false,
            |v| {
                expiry_label(
                    autosave::EXPIRY_LADDER[ladder_index(v, autosave::EXPIRY_LADDER.len())],
                )
            },
        ) {
            let chosen = autosave::EXPIRY_LADDER[ladder_index(step, autosave::EXPIRY_LADDER.len())];
            ed.autosave.expiry = (chosen > 0).then(|| Duration::from_secs(chosen as u64 * 3600));
            prefs::mark_dirty();
        }
    });
    controls::note(
        ui,
        p,
        "Only Umber's own copies are ever deleted. Nothing here can reach a file \
         you chose the place for: a document saved to your own folder stays \
         there whatever this says.",
    );

    ui.add_space(8.0);
    let where_they_go = autosave::internal_dir_label();
    ui.horizontal(|ui| {
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!("Copies are kept in {where_they_go}"))
                    .size(10.0)
                    .color(p.text_dim),
            )
            .truncate(),
        )
        .on_hover_text(where_they_go.as_str());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if autosave::CAN_REVEAL
                && controls::text_button(ui, p, "Open the folder", false, true)
                    .on_hover_text("Show Umber's autosave folder in the file manager.")
                    .clicked()
            {
                actions.reveal_autosaves = true;
            }
        });
    });
}

/// A ladder step, clamped — a rail's value is a float and the ends can land a
/// hair outside.
///
/// One function over both ladders, the autosave's expiry and the undo budget's,
/// because they are the same arithmetic and only the number of rungs differs.
/// They were two copies, and the second gained a caller when the budget's
/// readout became typable — which is the point at which two copies of four
/// characters' difference stop being a coincidence.
fn ladder_index(value: f32, rungs: usize) -> usize {
    // A ladder with no rungs has no index to answer with, and both callers pass
    // a `const` array that plainly has some. `saturating_sub` keeps the answer
    // in bounds of the arithmetic; only this says the caller is wrong.
    debug_assert!(rungs > 0, "a ladder needs at least one rung");
    (value.round().max(0.0) as usize).min(rungs.saturating_sub(1))
}

/// A number of hours as the dialog says it: for ever, in hours, or in days.
fn expiry_label(hours: u32) -> String {
    match hours {
        0 => "for ever".to_string(),
        1 => "1 hour".to_string(),
        h if h < 48 => format!("{h} hours"),
        h => {
            let days = h / 24;
            if days == 1 {
                "1 day".to_string()
            } else {
                format!("{days} days")
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Input & pen
// ---------------------------------------------------------------------------

/// Height of the trace, and of the strip drawn under it.
const TRACE_HEIGHT: f32 = 92.0;
const STRIP_HEIGHT: f32 = 88.0;

/// Widest the test strip's mark gets, in points, at full pressure.
const NIB_MAX: f32 = 9.0;

/// Where pressure comes from, and a live reading of the pointer stream.
///
/// Everything reported here comes out of [`crate::inputlog`], which records the
/// events as they arrive at the window. Nothing on this page *asks* the pressure
/// model anything: the resolved figure is the one the real call answered, and
/// the strip runs on a copy. Reading a diagnostic must not be able to change
/// what it is reading — which is a different thing from setting the source,
/// where changing what is read is the whole point.
///
/// The order is what somebody testing a pen does, in the order they do it.
/// What is arriving comes first because it depends on no setting and answers
/// the first question — is the tablet driver in mouse mode, or is the pen
/// reaching Umber at all. The source picker comes next, because the three
/// figures under it are what it decides. Then the readings it produced, then
/// somewhere to draw, then the prose.
///
/// The prose stays at the foot as one block rather than a caption under each
/// reading: it is read once and the readings are watched, so keeping it apart
/// is what lets the instruments sit on screen together, and what falls below
/// the fold is then the part it does no harm to scroll to.
fn input_pane(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    // No scroll area of its own any more. This pane is taller than the dialog
    // and used to carry one, which is half of why the dialog changed size
    // between panes; `pane` now scrolls every page the same way.
    route_section(ui, p, ed);
    ui.add_space(12.0);
    source_section(ui, p, ed);
    ui.add_space(12.0);
    pressure_section(ui, p, ed);
    ui.add_space(12.0);
    strip_section(ui, p, ed);
    ui.add_space(16.0);
    guide_section(ui, p, ed);
}

/// The three names a pressure source goes by, in one place.
///
/// The picker and the line above the test strip used to carry a copy each, on
/// two different tabs, with a comment on the second asking that they be kept in
/// step. One table is the version that cannot drift.
const SOURCES: [(PressureSource, &str); 3] = [
    (PressureSource::Device, "Device"),
    (PressureSource::Simulated, "Speed"),
    (PressureSource::Constant, "Off"),
];

/// Which route the events are arriving by, and what the last one was.
///
/// The first question, and the one that separates "the tablet driver is in
/// mouse mode" from "the pen is reaching Umber and something later is wrong".
fn route_section(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    ui.horizontal(|ui| {
        controls::section(ui, p, "What is arriving");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if controls::text_button(ui, p, "Clear", false, true)
                .on_hover_text("Throw away everything recorded so far and start again.")
                .clicked()
            {
                ed.input.clear();
            }
        });
    });

    ui.horizontal(|ui| {
        widgets::chip(
            ui,
            p,
            "Mouse events",
            &ed.input.mouse_events.to_string(),
            "CursorMoved and MouseInput. A mouse sends these, and so does a pen \
             whose tablet driver is in mouse mode, which is the usual reason a \
             pen behaves like one.",
        );
        widgets::chip(
            ui,
            p,
            "Touch / pen events",
            &ed.input.touch_events.to_string(),
            "WindowEvent::Touch. On Windows a pen arrives here, through WM_POINTER, \
             and sends no mouse events at all. Zero of these while you draw with a \
             pen means the pen is not reaching Umber as a pen.",
        );
        widgets::chip(
            ui,
            p,
            "…carrying pressure",
            &ed.input.with_force.to_string(),
            "How many of those touches carried a force reading. Touches arriving \
             with none is a driver or platform limit, not something Umber can \
             work around.",
        );
    });

    ui.add_space(4.0);
    let last = ed.input.ring.newest();
    controls::row(ui, p, "Last event", |ui| {
        // Right to left, so the position goes on first and ends up on the far
        // right, reading "Touch / pen — hovering    812, 430 px". Omitted
        // entirely before the first event rather than drawn as a dash: there is
        // no position, and a placeholder beside "nothing yet" only reads as one
        // more thing that is missing.
        if let Some(s) = last {
            ui.label(
                egui::RichText::new(format!("{:.0}, {:.0} px", s.pos.x, s.pos.y))
                    .monospace()
                    .size(text::TINY)
                    .color(p.text_dim),
            );
            ui.add_space(12.0);
        }
        ui.label(
            egui::RichText::new(match last {
                Some(s) => format!("{} · {}", s.route.label(), s.motion.label()),
                None => "nothing yet".to_string(),
            })
            .size(text::SMALL)
            .color(if last.is_some() { p.text } else { p.text_dim }),
        );
    });

    // What the last press was *taken to mean*, which is a different question
    // from what arrived and the one that settles a whole class of pen report.
    // Three gestures — the Alt-drag brush resize, the Pan tool and the Zoom
    // tool — were once decided in the mouse arm of the event loop alone, so
    // under a pen they silently became a stroke; this row is where that shows.
    // Recorded by `gesture::press`'s one real call, never recomputed here.
    let last_gesture = ed.input.last_gesture();
    controls::row(ui, p, "Last press became", |ui| {
        ui.label(
            egui::RichText::new(match last_gesture {
                Some(g) => g.label(),
                None => "nothing yet",
            })
            .size(text::SMALL)
            .color(if last_gesture.is_some() {
                p.text
            } else {
                p.text_dim
            }),
        );
    });

    // Which cursor Umber asked for. "The arrow is still under my pen" has two
    // causes that look identical from the outside — Umber never asked, or Umber
    // asked and the window system did not carry it out — and this is the only
    // reading that separates them. What it reports is the request, not the
    // screen, and the wording says so: nothing in this process can see what
    // Windows actually drew.
    //
    // The count is doing the real work and the reading beside it is context.
    // This pane lives in a modal, and while one is open egui answers the
    // modal's own layer for every point in the window — so `pen_dot` declines
    // everywhere and every frame you can *read* this on says "the ordinary
    // pointer". `InputLog` therefore skips those frames, and the count is
    // clobber-proof besides: opening the menu to get here is an ordinary
    // `Area`, so those frames do count, and they record the pen over the menu.
    let cursor = ed.input.cursor_hidden;
    let asked = ed.input.hidden_frames;
    // A figure inside the sentence rather than a second row, so "it has asked
    // before" and "it is not asking now" are one reading instead of two that
    // have to be held side by side.
    let words = match (cursor, asked) {
        (_, 0) => "Never asked to hide it".to_string(),
        (Some(true), _) => "None, so the canvas can draw its own dot".to_string(),
        (_, n) => format!("The ordinary pointer now; hidden on {n} earlier frames"),
    };
    controls::row(ui, p, "Cursor asked for", |ui| {
        ui.label(
            egui::RichText::new(&words)
                .size(text::SMALL)
                .color(if asked == 0 { p.text_dim } else { p.text }),
        )
        .on_hover_text(CURSOR_HELP);
    });
}

/// Why the row above is worth reading, what to do to make it say something,
/// and what it cannot tell you.
///
/// Long, and its own constant so that it can be — this is the one control in
/// Umber whose whole purpose is to be read by somebody diagnosing hardware
/// nobody here has. The *previous* version was three lines and asserted that
/// "the ordinary pointer" meant Umber had decided the pen was not over the
/// canvas; that was false whenever this dialog was open, which is whenever
/// anybody could read it.
const CURSOR_HELP: &str = "What Umber asked the window system for. That is not \
     the same as what ended up on screen: nothing in this process can see what \
     was actually drawn.\n\nFrames with a dialog over the canvas are left out, \
     because Umber correctly asks for an ordinary pointer on those and this one \
     is a dialog. So hover a pen over the canvas, then come back.\n\nIf the \
     count is rising and an arrow is still showing under the pen, the request \
     is being dropped below Umber. If it stays at zero, Umber never asked. Look \
     at the route and gesture rows above for why.";

/// Where pressure comes from: the one setting on this page, and the two knobs
/// that hang off one of its answers.
///
/// Above the readings rather than below them, because it is what they are
/// readings *of*. Somebody comparing the three sources flips the picker and
/// watches the meters, the trace and the strip underneath answer, which is the
/// gesture this page exists for and the one thing splitting it off onto a tab of
/// its own made impossible.
fn source_section(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    controls::section(ui, p, "Pressure source");

    let mut source = ed.pressure.source;
    ui.scope(|ui| {
        ui.set_max_width(320.0);
        if widgets::segmented(ui, p, &mut source, &SOURCES) {
            ed.pressure.source = source;
            prefs::mark_dirty();
        }
    });
    ui.add_space(6.0);

    match source {
        PressureSource::Device => controls::note(
            ui,
            p,
            "Touch screens report real pressure, and so do pens on Windows. Pens on \
             macOS and Linux do not reach Umber through the window system yet, so \
             there this behaves as Off. Pick Speed for a stand-in. A mouse always \
             paints at full pressure.",
        ),
        PressureSource::Simulated => controls::note(
            ui,
            p,
            "Pressure is derived from how fast the stroke is moving: fast goes \
             thin, slow goes thick.",
        ),
        PressureSource::Constant => controls::note(ui, p, "Every sample paints at full pressure."),
    }

    // These two knobs feed only the speed model, so they appear with it.
    // Showing them permanently, greyed, would imply the device path has a
    // sensitivity to set, which it does not.
    if source == PressureSource::Simulated {
        ui.add_space(14.0);
        controls::section(ui, p, "Speed model");
        ui.scope(|ui| {
            ui.set_max_width(320.0);
            if widgets::slider_row(
                ui,
                p,
                "Speed for minimum pressure",
                &mut ed.pressure.max_speed,
                300.0..=8000.0,
                true,
                |v| format!("{v:.0} px/s"),
            ) {
                prefs::mark_dirty();
            }
            ui.add_space(8.0);
            if widgets::slider_row(
                ui,
                p,
                "Responsiveness",
                &mut ed.pressure.responsiveness,
                0.02..=1.0,
                false,
                |v| format!("{:.0}%", v * 100.0),
            ) {
                prefs::mark_dirty();
            }
        });
        controls::note(
            ui,
            p,
            "How quickly simulated pressure chases the speed. Lower is smoother \
             and lags further behind.",
        );
    }
}

/// The two pressure figures, and the trace of them.
///
/// Headed for what it shows rather than "Pressure", now that the section above
/// it is about pressure too — and "Reported and resolved" is the distinction
/// the two meters are here to draw.
fn pressure_section(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    controls::section(ui, p, "Reported and resolved");

    let last = ed.input.ring.newest();
    widgets::value_meter(
        ui,
        p,
        "Reported by the device",
        last.and_then(|s| s.reported),
        "none",
    );
    widgets::value_meter(
        ui,
        p,
        "Resolved by Umber",
        last.and_then(|s| s.resolved),
        "not resolved",
    );

    ui.add_space(8.0);
    widgets::pressure_graph(
        ui,
        p,
        TRACE_HEIGHT,
        inputlog::Ring::CAP,
        ed.input
            .ring
            .recent(inputlog::Ring::CAP)
            .map(|s| widgets::TracePoint {
                reported: s.reported,
                resolved: s.resolved,
            }),
    );
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        legend(ui, p, p.accent, "reported");
        ui.add_space(10.0);
        legend(ui, p, p.text_muted, "resolved");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(format!("last {} events", inputlog::Ring::CAP))
                    .size(text::TINY)
                    .color(p.text_dim),
            );
        });
    });
}

/// A short bar of colour and a name, for the trace's two lines.
fn legend(ui: &mut egui::Ui, p: &Palette, colour: Color32, label: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(14.0, 10.0), Sense::hover());
    ui.painter().rect_filled(
        Rect::from_center_size(rect.center(), vec2(14.0, 2.5)),
        1.25,
        colour,
    );
    ui.label(
        egui::RichText::new(label)
            .size(text::TINY)
            .color(p.text_muted),
    );
}

/// The scribble strip: somewhere to drag that draws the live pressure.
///
/// The source it is running under is still named on the same line, even though
/// the picker is now a few sections up: the strip behaves completely
/// differently on Device, Speed and Off, and the pane is long enough that the
/// picker can be scrolled off the top while somebody is scribbling. The button
/// that used to sit beside it has gone with the tab it led to.
fn strip_section(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    ui.horizontal(|ui| {
        controls::section(ui, p, "Try it");
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(
                egui::RichText::new(format!(
                    "pressure from {}",
                    source_label(ed.pressure.source)
                ))
                .size(text::TINY)
                .color(p.text_dim),
            );
        });
    });
    test_strip(ui, p, ed);
}

/// The name the picker gives a source, so the strip's line agrees with it.
fn source_label(source: PressureSource) -> &'static str {
    SOURCES
        .iter()
        .find(|(s, _)| *s == source)
        .map_or("", |(_, label)| label)
}

/// What all of the above means, and what is not on the page at all.
///
/// One block rather than a caption under each reading. The readings are watched
/// and this is read once, so keeping them apart is what lets all four
/// instruments sit on screen together — and the tilt statement belongs here for
/// the same reason it is a sentence rather than a meter: a tilt readout sitting
/// at zero would look like a device answering, when in fact nothing ever asks.
fn guide_section(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    controls::section(ui, p, "What to look for");

    controls::note(
        ui,
        p,
        "Hover a pen over the tablet without touching it. “Touch / pen, hovering” \
         means Umber can see it.\n\nIf only the mouse counter moves, the driver \
         is sending the pen as a mouse and no pressure will ever arrive. That is \
         a tablet setting, not an Umber one.",
    );
    ui.add_space(6.0);
    controls::note(
        ui,
        p,
        "Reported and resolved are two different numbers, and the difference is \
         the point.\n\n“Reported” is exactly what the device sent. “None” means \
         it sent no reading at all, which the window system cannot tell apart \
         from a pen a hair off the glass, so Umber has to decide between them \
         itself.\n\n“Resolved” is what the brush was actually given, recorded \
         from the one real call rather than worked out again for the display.",
    );
    ui.add_space(6.0);
    controls::note(
        ui,
        p,
        "A gap in a line is a sample with no figure, never a zero. Draw a stroke \
         and lift off slowly: the reported line should slope down to nothing. If \
         it instead stops partway and the resolved line jumps back to the top, \
         pressure is not reaching zero and every stroke will end in a blob.",
    );
    ui.add_space(6.0);
    controls::note(
        ui,
        p,
        "The strip is its own picture. It goes through no document, no layer and \
         no undo history, and it resolves through a copy of the pressure model \
         reset on each press. Asking the real one a second time would disturb \
         the stroke it is driving.\n\nOn Speed the copy measures the strip's own \
         pixels rather than document pixels, so the threshold reads a little \
         differently here than on the canvas.",
    );

    ui.add_space(6.0);
    // Reported at all because a value that does arrive is worth showing, and the
    // only way anyone will ever find out that one does is by looking. iOS is the
    // single platform whose force is `Calibrated`, and the stylus altitude rides
    // inside that; Windows Ink sends `Normalized`, which has nowhere to carry
    // one.
    match ed.input.ring.newest().and_then(|s| s.altitude) {
        Some(radians) => {
            controls::row(ui, p, "Stylus altitude", |ui| {
                ui.label(
                    egui::RichText::new(format!("{:.1} degrees", radians.to_degrees()))
                        .monospace()
                        .size(text::TINY)
                        .color(p.text),
                );
            });
            controls::note(
                ui,
                p,
                "90 is upright. No brush setting follows tilt yet, so nothing is \
                 done with this, but it is arriving.",
            );
        }
        None => controls::note(
            ui,
            p,
            "There is no tilt reading. The only place winit has for one is the \
             stylus altitude inside a calibrated force, which is iOS's form. \
             Windows Ink sends a normalised force with nowhere to put an angle, \
             and macOS and Linux send no pen events at all.\n\nTilt needs a \
             native tablet path, which is not built, so this says so rather \
             than showing a zero.",
        ),
    }
}

/// A strip to draw in, painted from what the pointer stream is doing.
///
/// Self-contained on purpose: it is its own picture, drawn straight out of the
/// sample ring. It reaches no document, no layer, no undo history and no GPU —
/// somebody testing a tablet should not have to open a document first, nor find
/// their canvas scribbled on afterwards.
fn test_strip(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), STRIP_HEIGHT),
        Sense::click_and_drag(),
    );
    let painter = ui.painter().with_clip_rect(rect);
    painter.rect_filled(rect, metrics::RADIUS_LARGE, p.backdrop);
    painter.rect_stroke(
        rect,
        metrics::RADIUS_LARGE,
        Stroke::new(
            1.0,
            if ed.input.probing() {
                p.accent
            } else {
                p.border
            },
        ),
        egui::StrokeKind::Inside,
    );

    // A press starts the strip's own model and a release ends it. Both from
    // egui's drag state rather than from the sample ring, because the ring
    // records what the *window* is doing and this has to be about this widget.
    let now = ed.now();
    if response.drag_started() || response.is_pointer_button_down_on() && !ed.input.probing() {
        let model = ed.pressure;
        ed.input.begin_probe(model, now);
    } else if !response.is_pointer_button_down_on() && ed.input.probing() {
        ed.input.end_probe();
    }

    if !ed.input.probing() && ed.input.probe_started == f64::MAX {
        painter.text(
            rect.center(),
            Align2::CENTER_CENTER,
            "Drag here",
            FontId::proportional(text::SMALL),
            // The strip is filled with `backdrop` above, so this is the fourth
            // mark in the interface drawn on the canvas pit and it takes the
            // same derived ink the other three do. It was `text_dim`, which on
            // Krita's mid-grey pit is 1.34:1 — a prompt saying how to use the
            // control, invisible. See `theme::contrast`.
            contrast::ink_on(p.backdrop, Ink::Dim),
        );
        return;
    }

    // Only this drag: `begin_probe` stamps the moment it started, so the
    // previous scribble goes as soon as a new one begins rather than
    // accumulating into an unreadable tangle.
    let started = ed.input.probe_started;
    let scale = ed.pixels_per_point.max(1e-3);
    let mut previous: Option<(egui::Pos2, f32)> = None;
    for sample in ed.input.ring.iter() {
        if sample.at < started {
            continue;
        }
        // Resolved is what the strip is showing; reported is the fallback for a
        // sample nothing resolved, so a pen still draws something on the frame
        // its press was noticed.
        let Some(pressure) = sample.resolved.or(sample.reported) else {
            previous = None;
            continue;
        };
        let at = egui::pos2(sample.pos.x / scale, sample.pos.y / scale);
        let half = inputlog::nib_half_width(pressure, NIB_MAX);
        if let Some((from, from_half)) = previous {
            // A tapered quad between the two dots, so the width follows the
            // pressure along the segment rather than stepping at each sample.
            let along = at - from;
            let length = along.length();
            if length > 1e-3 {
                let across = egui::vec2(-along.y, along.x) / length;
                painter.add(egui::Shape::convex_polygon(
                    vec![
                        from + across * from_half,
                        at + across * half,
                        at - across * half,
                        from - across * from_half,
                    ],
                    p.text_strong,
                    Stroke::NONE,
                ));
            }
        }
        painter.circle_filled(at, half, p.text_strong);
        previous = Some((at, half));
    }
}

// ---------------------------------------------------------------------------
// Themes
// ---------------------------------------------------------------------------

/// What the Themes pane is holding between frames: the library, the fields
/// being typed into, and a Delete that has been pressed once.
///
/// In egui's temporary store rather than on [`Editor`] for the reason
/// `palettelib`'s state is: it is interaction state of one pane, nothing
/// outside this file has any use for it, and reading the library at launch for
/// somebody who has never opened this page would be a directory read — and
/// possibly a notice about a file that would not parse — for a feature they
/// have not asked for.
#[derive(Clone)]
struct Themes {
    /// The library, or why there is none. Two states rather than an `Option`,
    /// because "there is nowhere to keep themes on this system" is a sentence
    /// the controls have to be able to show instead of simply being dead —
    /// `brushlib::Store`'s and `palettelib::Store`'s arrangement.
    store: Result<std::sync::Arc<ThemeLibrary>, String>,
    /// Which theme [`Themes::hex`] and [`Themes::name`] were filled from, so a
    /// different theme being picked refills them.
    ///
    /// The empty string is a built-in, which has no fields.
    filled_from: String,
    /// One typed hex per token, in [`Token::ALL`] order.
    ///
    /// The buffer is the state's own and is edited in place: a `TextEdit`'s
    /// text belongs to the caller and the pane is rebuilt every frame, so a
    /// local copy would lose a character per frame.
    hex: Vec<String>,
    name: String,
    /// The id of the theme whose Delete has been pressed once. Deleting a theme
    /// cannot be undone — the history covers painting only — so it asks.
    confirming: Option<String>,
    /// The token whose colour is being chosen on the wheel, if any.
    picking: Option<Picking>,
}

/// One token being mixed on Umber's own colour picker.
///
/// [`Picking::hsv`] is the state, seeded once when the picker opens and never
/// re-derived from the token afterwards — the rule the whole picker is built
/// on. Hue is undefined for a grey, and half the tokens in a theme are within
/// a couple of levels of one, so a hue read off the colour each frame would
/// snap back to red the moment the value was dragged down.
#[derive(Clone, Copy, Debug)]
struct Picking {
    token: Token,
    hsv: umber_core::Hsv,
    /// A colour has been chosen that the theme file does not yet hold.
    ///
    /// The palette is written **live** and the file is not, and the two are
    /// different costs: the palette is the interface repainting in the colour
    /// under the pointer, which is the whole point of mixing a theme against
    /// the thing it is for, while a `ThemeLibrary` write reaches the disk
    /// immediately — so a drag around the hue ring that saved as it went would
    /// be a file write per frame. `edit_current`'s rule in `palettelib`, in the
    /// one place here that has a gesture rather than a keystroke behind it.
    unsaved: bool,
}

impl Themes {
    fn library(&self) -> Option<&std::sync::Arc<ThemeLibrary>> {
        self.store.as_ref().ok()
    }

    fn writable(&self) -> bool {
        self.store.is_ok()
    }

    /// The tooltip for a control that writes when there is nothing to write to.
    /// Never invented wording: it is what the library itself reported.
    fn why_not(&self) -> &str {
        match &self.store {
            Ok(_) => "",
            Err(why) => why,
        }
    }

    /// Refill the typed fields from the theme in hand, when it is not the one
    /// they already hold.
    fn refill(&mut self, ed: &Editor) {
        let id = ed.custom_theme.as_ref().map_or("", |t| t.id.as_str());
        if self.filled_from == id && self.hex.len() == Token::ALL.len() {
            return;
        }
        self.filled_from = id.to_owned();
        let palette = ed.palette();
        self.hex = Token::ALL
            .into_iter()
            .map(|token| themelib::hex(palette.token(token)))
            .collect();
        self.name = ed
            .custom_theme
            .as_ref()
            .map_or(String::new(), |t| t.name.clone());
        self.confirming = None;
        // A picker open on a token of the theme that has just been put down
        // would go on writing colours into the one now in hand.
        self.picking = None;
    }
}

fn themes_id() -> egui::Id {
    egui::Id::new("settings-themes")
}

/// Read the pane's state back, reading the library off disk on the first frame.
fn load_themes(ctx: &egui::Context, ed: &mut Editor) -> Themes {
    let mut state = ctx
        .data(|d| d.get_temp::<Themes>(themes_id()))
        .unwrap_or_else(|| {
            let store = match ThemeLibrary::load() {
                Ok(library) => {
                    // A file that would not read means a theme somebody made is not
                    // in the row, which is worth one dialog on the first frame the
                    // pane is drawn. The editor's own notice rather than a strip of
                    // this page's, so there is one way a message reaches the user.
                    if !library.warnings().is_empty() {
                        ed.notice = Some(Notice {
                            title: "Some themes could not be read".to_owned(),
                            lines: library.warnings().to_vec(),
                        });
                    }
                    Ok(std::sync::Arc::new(library))
                }
                Err(e) => Err(e.to_string()),
            };
            Themes {
                store,
                filled_from: String::new(),
                hex: Vec::new(),
                name: String::new(),
                confirming: None,
                picking: None,
            }
        });
    // The theme in hand may have gone — deleted in another window, or its file
    // removed between sessions — in which case `Editor::palette` is already
    // falling back to the built-in and the row must not draw it as selected.
    if let (Some(theme), Some(library)) = (&ed.custom_theme, state.library())
        && library.get(&theme.id).is_none()
    {
        ed.custom_theme = None;
        prefs::mark_dirty();
    }
    state.refill(ed);
    state
}

fn store_themes(ctx: &egui::Context, state: Themes) {
    ctx.data_mut(|d| d.insert_temp(themes_id(), state));
}

/// Put a library in the context before the pane is drawn, so that it reads that
/// one instead of the user's.
///
/// [`load_themes`] reads the directory only when there is no state yet — the
/// arrangement `palettelib` keeps — so seeding the state is the whole of it,
/// and no global has to be reachable from the drawing path.
///
/// It exists because two things that draw this pane must not read whatever
/// themes the machine happens to hold. **`docshot`** writes
/// `docs/images/settings-themes.png`, which is committed: a card, with its
/// name, for every theme the person regenerating it happens to have is a
/// contributor's own workspace published in the README — the leak
/// `prefs::set_config_path_label` already exists to stop, one door over. And
/// the pane's **measurements** would otherwise be taken against a card row of
/// a length nobody chose, so the same test would measure something different on
/// every machine.
pub(crate) fn stage_themes(ctx: &egui::Context, library: ThemeLibrary) {
    store_themes(
        ctx,
        Themes {
            store: Ok(std::sync::Arc::new(library)),
            filled_from: String::new(),
            hex: Vec::new(),
            name: String::new(),
            confirming: None,
            picking: None,
        },
    );
}

/// Forget whatever the Themes pane was in the middle of — a Delete pressed
/// once, and anything typed into a field and not committed.
///
/// The library is deliberately *kept*: it is a directory read, and throwing it
/// away would re-read it every time somebody looked at another page. What goes
/// is the state that means "you are part way through something".
///
/// Called on every frame the pane is not in front, including every frame the
/// dialog is shut — so it returns as early as it can rather than taking egui's
/// data lock twice for nothing, exactly as [`stop_listening`] does. Emptying
/// `hex` is what makes [`Themes::refill`] run again on the way back in, since
/// its early return needs a full table.
fn forget_themes_edit(ctx: &egui::Context) {
    let Some(mut state) = ctx.data(|d| d.get_temp::<Themes>(themes_id())) else {
        return;
    };
    if state.confirming.is_none() && state.hex.is_empty() && state.picking.is_none() {
        return;
    }
    state.confirming = None;
    // A picker left open would come back the next time somebody opened this
    // page, over a token they chose a page ago. Nothing is lost by dropping it:
    // the colour is already in the palette *and* in the file — a colour reaches
    // the file the moment the pointer comes up, and walking to another page
    // takes at least one release.
    state.picking = None;
    state.filled_from = String::new();
    state.hex.clear();
    state.name.clear();
    store_themes(ctx, state);
}

/// Run a write against the library and turn a failure into something the user
/// can read rather than a log line nobody sees.
///
/// Every [`ThemeLibrary`] write reaches the disk immediately — see
/// `themes_pane`'s note on why there is no Save button — so this is also where
/// "it did not get written" becomes visible. `None` means it did not happen.
fn write_theme<T>(
    state: &mut Themes,
    ed: &mut Editor,
    what: &str,
    op: impl FnOnce(&mut ThemeLibrary) -> Result<T, themelib::ThemeError>,
) -> Option<T> {
    let Ok(library) = &mut state.store else {
        return None;
    };
    match op(std::sync::Arc::make_mut(library)) {
        Ok(value) => Some(value),
        Err(e) => {
            ed.notice = Some(Notice {
                title: what.to_owned(),
                lines: vec![e.to_string()],
            });
            None
        }
    }
}

/// Put a theme from the library in hand, and keep the fallback beside it.
///
/// `UiState::theme` stays a *built-in*, always: it is what `Editor::palette`
/// falls back to when the file has gone, so it has to be the one this theme was
/// made from rather than left on whatever was showing before.
fn use_custom(ed: &mut Editor, theme: &themelib::CustomTheme) {
    ed.ui.theme = theme.base;
    ed.custom_theme = Some(theme.clone());
    prefs::mark_dirty();
}

fn themes_pane(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    let mut state = load_themes(ui.ctx(), ed);

    // Wrapped, because the row grows by a card for every theme somebody makes
    // and the pane is one fixed width — see the note on [`WIDTH`]. The dialog
    // butts its rail against its pane with no gutter, and that zero horizontal
    // spacing is inherited all the way down here, which left the cards
    // touching; set rather than left to the default, because the default is
    // whatever the enclosing layout last said.
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = vec2(CARD_GAP, CARD_GAP);
        let mut built_in = None;
        for kind in ThemeKind::ALL {
            let selected = ed.custom_theme.is_none() && ed.ui.theme == kind;
            // In the accent that is chosen, not the design's authored Umber:
            // the card's one coloured mark is the accent bar, and drawn from
            // `Palette::of` it advertised a colour the interface would not
            // show. The same argument `accent_choice`'s own swatches already
            // make for reading `accent.ink` rather than `Accent::swatch`.
            let swatch = Palette::with_accent(kind, ed.ui.accent);
            if theme_card(ui, p, &swatch, kind.label(), selected) {
                built_in = Some(kind);
            }
        }
        // Which card was clicked, applied after the row: putting a theme in
        // hand while the row is still being drawn would leave the cards after
        // it disagreeing with the ones before about which is in use. The rule
        // the layer panel's "All" box already follows — and it is also what
        // keeps this to one clone on a click rather than a copy of every theme
        // in the library on every frame.
        let mut chosen = None;
        if let Some(library) = state.library() {
            for (at, theme) in library.themes().iter().enumerate() {
                let selected = ed.custom_theme.as_ref().is_some_and(|t| t.id == theme.id);
                if theme_card(ui, p, &theme.palette, &theme.name, selected) {
                    chosen = Some(at);
                }
            }
        }
        let make = new_theme_card(ui, p, &state);

        if let Some(kind) = built_in {
            ed.ui.theme = kind;
            ed.custom_theme = None;
            prefs::mark_dirty();
            // The fields are filled from the theme in hand, and it has just
            // changed. `load_themes` refills at the top of the frame, so
            // without this the editor below would spend one frame showing the
            // colours of the theme that was in hand a moment ago.
            state.refill(ed);
        }
        if let Some(at) = chosen
            && let Some(theme) = state.library().and_then(|l| l.themes().get(at).cloned())
        {
            use_custom(ed, &theme);
            state.refill(ed);
        }
        if make {
            new_theme(&mut state, ed);
        }
    });

    ui.add_space(14.0);
    theme_editor(ui, p, ed, &mut state);

    store_themes(ui.ctx(), state);

    ui.add_space(16.0);
    ui.label(
        egui::RichText::new("Layout")
            .size(text::SMALL)
            .color(p.text_dim),
    );
    ui.add_space(6.0);
    // The left-handed mirror that used to live here is gone, and so is the tool
    // rail's own side setting that outlived it: the rail is a module now, and
    // every part of the workspace moves by being dragged in layout edit mode.
    ui.label(
        egui::RichText::new(
            "Every module, the tool rail included, is arranged by dragging it. \
             Turn on Window, Customise layout to move them; drop one at the edge \
             of a column to start a new column beside it. The same menu resets \
             the layout if it goes wrong.",
        )
        .size(10.0)
        .color(p.text_dim),
    );
}

/// A miniature of the workspace in that theme, so the choice is visual rather
/// than a name you have to try to remember the look of.
///
/// Takes the palette rather than a [`ThemeKind`], because a theme somebody made
/// is a palette and has no kind — and drawing both from one function is what
/// makes a custom theme's card the same card, rather than a second one that has
/// to be kept looking like this one.
fn theme_card(
    ui: &mut egui::Ui,
    p: &Palette,
    swatch: &Palette,
    name: &str,
    selected: bool,
) -> bool {
    let (rect, response) = ui.allocate_exact_size(vec2(CARD[0], CARD[1]), Sense::click());

    let painter = ui.painter();
    let body = Rect::from_min_size(rect.min, vec2(rect.width(), 74.0));

    // Every band has to round wherever it meets the card's edge and stay square
    // everywhere else. egui clips rectangularly, so a rounded frame does not
    // trim what is painted inside it — a square band simply covers the corner,
    // and the theme's colour appears outside the card's outline.
    let r = metrics::RADIUS_LARGE as u8;
    let top = egui::CornerRadius {
        nw: r,
        ne: r,
        sw: 0,
        se: 0,
    };
    let bottom = egui::CornerRadius {
        nw: 0,
        ne: 0,
        sw: r,
        se: r,
    };
    let top_left = egui::CornerRadius {
        nw: r,
        ne: 0,
        sw: 0,
        se: 0,
    };
    let top_right = egui::CornerRadius {
        nw: 0,
        ne: r,
        sw: 0,
        se: 0,
    };

    painter.rect_filled(rect, metrics::RADIUS_LARGE, swatch.window);
    painter.rect_filled(body, top, swatch.backdrop);

    // Rail, canvas, dock — the design's three-band miniature.
    painter.rect_filled(
        Rect::from_min_size(body.left_top(), vec2(14.0, body.height())),
        top_left,
        swatch.chrome,
    );
    painter.rect_filled(
        Rect::from_min_size(
            egui::pos2(body.right() - 26.0, body.top()),
            vec2(26.0, body.height()),
        ),
        top_right,
        swatch.dock,
    );
    painter.rect_filled(
        Rect::from_center_size(body.center(), vec2(26.0, 26.0)),
        0.0,
        swatch.window,
    );
    painter.rect_filled(
        Rect::from_min_size(
            egui::pos2(body.right() - 22.0, body.top() + 10.0),
            vec2(14.0, 3.0),
        ),
        1.5,
        swatch.accent,
    );

    // Name strip along the foot, in the *theme's* chrome, so the card reads as
    // a sample of the theme rather than of the current one.
    let strip = Rect::from_min_size(
        egui::pos2(rect.left(), body.bottom()),
        vec2(rect.width(), rect.height() - body.height()),
    );
    painter.rect_filled(strip, bottom, swatch.chrome);
    // Truncated to the strip rather than allowed to run off it: a name is
    // something somebody typed, and a card whose label overran would paint over
    // the card beside it.
    let room = strip.width() - if selected { 56.0 } else { 20.0 };
    painter.text(
        strip.left_center() + vec2(10.0, 0.0),
        Align2::LEFT_CENTER,
        widgets::elide(painter, name, text::SMALL, room.max(20.0)),
        FontId::proportional(text::SMALL),
        swatch.text_strong,
    );
    if selected {
        painter.text(
            strip.right_center() - vec2(10.0, 0.0),
            Align2::RIGHT_CENTER,
            "in use",
            FontId::proportional(9.0),
            swatch.accent,
        );
    }

    painter.rect_stroke(
        rect,
        metrics::RADIUS_LARGE,
        Stroke::new(
            if selected { 2.0 } else { 1.0 },
            if selected { p.accent } else { p.border },
        ),
        egui::StrokeKind::Inside,
    );

    response.clicked()
}

/// The design's dashed "New theme" card.
///
/// Live: it copies the theme in front of the user into their own library. That
/// is what "new" has to mean here — a theme built from nothing is a palette of
/// transparent black, which is an interface nobody can see well enough to fix —
/// and it is what every application that has this feature means by it.
///
/// Returns whether it was clicked. Disabled — with the library's own wording,
/// never invented — where there is nowhere to write or no room left, because a
/// control that is live and then refuses is the one this project keeps
/// refusing.
fn new_theme_card(ui: &mut egui::Ui, p: &Palette, state: &Themes) -> bool {
    let room = state.library().is_some_and(|library| library.has_room());
    let live = state.writable() && room;
    let (rect, response) = ui.allocate_exact_size(
        vec2(CARD[0], CARD[1]),
        // A dead card still senses hover, because the tooltip explaining why it
        // is dead is the whole reason to draw it rather than hide it —
        // `controls::text_button`'s rule.
        if live { Sense::click() } else { Sense::hover() },
    );
    let painter = ui.painter();
    let dim = if live && response.hovered() {
        p.accent
    } else {
        p.border
    };

    // A dashed rounded rect: egui has no dash pattern, so the border is drawn
    // as short segments along each edge.
    let dash = |from: egui::Pos2, to: egui::Pos2| {
        let span = to - from;
        let len = span.length();
        let steps = (len / 8.0).round().max(1.0) as usize;
        for i in 0..steps {
            let a = from + span * (i as f32 / steps as f32);
            let b = from + span * ((i as f32 + 0.55) / steps as f32);
            painter.line_segment([a, b], Stroke::new(1.0, dim));
        }
    };
    dash(rect.left_top(), rect.right_top());
    dash(rect.right_top(), rect.right_bottom());
    dash(rect.right_bottom(), rect.left_bottom());
    dash(rect.left_bottom(), rect.left_top());

    let plus = Rect::from_center_size(rect.center() - vec2(0.0, 9.0), egui::Vec2::splat(16.0));
    controls::draw_glyph(painter, plus, Glyph::Plus, p.text_dim.gamma_multiply(0.5));
    painter.text(
        rect.center() + vec2(0.0, 14.0),
        Align2::CENTER_CENTER,
        "New theme",
        FontId::proportional(text::TINY),
        p.text_dim.gamma_multiply(0.5),
    );

    let tip = if live {
        "Copy the theme in use into your own library, and edit the copy"
    } else if !state.writable() {
        state.why_not()
    } else {
        "Your library already holds as many themes as Umber reads back"
    };
    response.on_hover_text(tip).clicked()
}

/// Copy the theme in front of the user into their library, and put it in hand.
fn new_theme(state: &mut Themes, ed: &mut Editor) {
    let from = ed
        .custom_theme
        .as_ref()
        .map_or_else(|| ed.ui.theme.label().to_owned(), |t| t.name.clone());
    let palette = ed.palette();
    let base = ed.ui.theme;
    let Some(id) = write_theme(state, ed, "Could not make a theme", |library| {
        library.duplicate(&from, base, palette)
    }) else {
        return;
    };
    let Some(made) = state
        .library()
        .and_then(|library| library.get(&id).cloned())
    else {
        return;
    };
    use_custom(ed, &made);
    // The fields are filled from the theme in hand, and the theme in hand has
    // just changed.
    state.refill(ed);
}

/// The design's theme editor.
///
/// A built-in is an *inspector*: every row is a real token out of the palette
/// in use, so it tells the truth about the running theme, and none of them can
/// be typed into, because a built-in is compiled into the binary and a change
/// written there would survive until the next release and then vanish —
/// `Library::collections`' argument. A theme out of the user's own library is
/// the same rows, editable.
///
/// **There is no Save button, and that is decided rather than overlooked.**
/// Every other control on this page writes itself out — `prefs::mark_dirty` and
/// `flush_if_idle` — and a `ThemeLibrary` write reaches the disk immediately,
/// as `PaletteLibrary`'s do. So a change here is already saved by the time a
/// Save could be clicked, and a button that did nothing new would be exactly
/// the control this project refuses everywhere else. The line under the heading
/// says so, because "where did my Save go" is a real question.
fn theme_editor(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor, state: &mut Themes) {
    Frame::NONE
        .fill(p.window)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(metrics::RADIUS_LARGE)
        .show(ui, |ui| {
            Frame::NONE
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    theme_editor_header(ui, p, ed, state);
                });

            let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
            ui.painter().rect_filled(line, 0.0, p.border);

            Frame::NONE
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    // Two columns, as the design lays them out. The gap goes
                    // *between* the pair and not after it, and the columns are
                    // sized from what is left over once it has been taken off —
                    // it used to be `(available - GAP) * 0.5` with a `GAP` after
                    // every row, so each line was one gap wider than the box it
                    // was in. The box grew, the pane grew, and the Themes page
                    // came out forty points wider than every other page of a
                    // dialog whose whole point is being one size.
                    let column = ((ui.available_width() - TOKEN_GAP) * 0.5).max(1.0);
                    let editable = ed.custom_theme.is_some();
                    for group in TokenGroup::ALL {
                        token_heading(ui, p, group.label());
                        for pair in group.tokens().chunks(2) {
                            ui.horizontal(|ui| {
                                // Stated rather than inherited. The gap between
                                // the columns is `TOKEN_GAP` and the columns are
                                // sized from what is left after it, so a line
                                // that also paid whatever horizontal spacing the
                                // enclosing layout happened to be using would be
                                // wider than the box by exactly that. It is zero
                                // in the dialog today — the rail butts against
                                // the pane — which is precisely the kind of
                                // thing that fits until somebody changes it
                                // three files away.
                                ui.spacing_mut().item_spacing.x = 0.0;
                                for (n, token) in pair.iter().enumerate() {
                                    if n > 0 {
                                        ui.add_space(TOKEN_GAP);
                                    }
                                    ui.scope(|ui| {
                                        ui.set_width(column);
                                        token_row(ui, p, ed, state, *token, editable);
                                    });
                                }
                            });
                        }
                        ui.add_space(6.0);
                    }

                    // Only for a built-in: the four accents are a shortcut for
                    // re-hueing a compiled-in palette, and a theme somebody made
                    // carries its accent as two of its own rows above. Drawing
                    // it here anyway would be a control that overwrote one of
                    // the colours they had just chosen — so it is not drawn,
                    // rather than drawn disabled.
                    if ed.custom_theme.is_none() {
                        accent_choice(ui, p, ed);
                    }
                });
        });

    // After the box and not inside a row of it. A modal is an `Area` and is not
    // clipped by the scroll area the pane is in, so where it is *written* only
    // decides what has already been drawn underneath it — and written here it
    // is written once, where a call inside `token_row` would be one per token.
    token_picker(ui, p, ed, state);
}

/// The editor's heading line: what is being edited, and what can be done with
/// it.
fn theme_editor_header(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor, state: &mut Themes) {
    ui.horizontal(|ui| {
        // The dialog sets the horizontal spacing to zero so the rail can butt
        // against the pane, and that zero is inherited all the way down here —
        // which is what left the Export and Save buttons touching. See
        // `metrics::BUTTON_GAP`.
        ui.spacing_mut().item_spacing.x = metrics::BUTTON_GAP;
        ui.label(
            egui::RichText::new("Theme editor")
                .size(text::CONTROL)
                .color(p.text_strong)
                .strong(),
        );

        // Collected and applied after the line, so the row has one writer per
        // frame: the buttons are drawn from what the theme was at the top of
        // the line, and a delete landing half way through would leave the rest
        // of the row naming a theme that had gone. The rule the layer panel's
        // "All" box already follows.
        let mut request: Option<Request> = None;
        // A rename is not one of those, and cannot be: clicking any of the
        // buttons takes the focus off the name field, so the two arrive in the
        // *same* frame. Collected separately and applied first, or a name typed
        // and then Exported would export under the name it had before — and a
        // name typed and then Deleted would spend the click on the rename and
        // need a second one.
        let mut renamed = false;

        controls::button_row(ui, |ui| {
            if let Some(theme) = &ed.custom_theme {
                let confirming = state.confirming.as_deref() == Some(theme.id.as_str());
                let label = if confirming { "Delete?" } else { "Delete" };
                if controls::text_button(ui, p, label, confirming, true)
                    .on_hover_text(if confirming {
                        "Click again to delete this theme. It cannot be undone: the \
                         history covers painting only."
                    } else {
                        "Delete this theme"
                    })
                    .clicked()
                {
                    request = Some(if confirming {
                        Request::Delete
                    } else {
                        Request::Confirm
                    });
                }
                if controls::text_button(ui, p, "Export…", false, true)
                    .on_hover_text("Write this theme out as a file you can keep or pass on")
                    .clicked()
                {
                    request = Some(Request::Export);
                }
            }
            let room = state.library().is_some_and(|library| library.has_room());
            let can_import = state.writable() && room;
            if controls::text_button(ui, p, "Import…", false, can_import)
                .on_hover_text(if can_import {
                    "Bring an .umbertheme file into your library"
                } else if !state.writable() {
                    state.why_not()
                } else {
                    "Your library already holds as many themes as Umber reads back"
                })
                .clicked()
            {
                request = Some(Request::Import);
            }

            // The name, filling whatever the buttons left. A real `TextEdit`,
            // so `ui::draw`'s one `set_typing` call already stops the canvas
            // hearing every keystroke — see the rule under Interface.
            match &ed.custom_theme {
                Some(_) => {
                    let width = NAME_FIELD.min(ui.available_width() - 16.0).max(40.0);
                    let field = inset_field(
                        ui,
                        p,
                        egui::Id::new("theme-name-field"),
                        &mut state.name,
                        width,
                        FontId::proportional(text::SMALL),
                    );
                    // On losing focus rather than on every keystroke, unlike
                    // the colours: a rename moves the card in a list sorted by
                    // name, and a row that jumped under the pointer on every
                    // letter would be unusable. An emptied field is not a
                    // nameless theme — the model substitutes "Untitled theme".
                    //
                    // **Anything that takes the focus while this page is still
                    // drawn keeps what was typed; anything that takes the page
                    // away abandons it.** Clicking Export, or another field, is
                    // the first. Clicking another settings tab, or shutting the
                    // dialog — which is what Escape does here, since egui's
                    // `TextEdit` handles no `Key::Escape` and `egui::Modal`
                    // takes it — is the second: this row is simply not drawn
                    // again, `lost_focus` is never observed, and the next
                    // frame's `forget_themes_edit` empties the buffer. That is
                    // the abandon Escape looks like it should be, and leaving
                    // the buffer instead would be worse than either: reopening
                    // the page would show a name the theme does not have, whose
                    // next blur applied a rename nobody asked for twice.
                    renamed = field.lost_focus();
                }
                None => {
                    ui.label(
                        egui::RichText::new(format!(
                            "{} is built in, so these are read-only",
                            ed.ui.theme.label()
                        ))
                        .size(10.0)
                        .color(p.text_dim),
                    );
                }
            }
        });

        if renamed {
            rename_theme(state, ed);
        }
        if let Some(request) = request {
            act_on(request, state, ed);
        }
    });

    controls::note(
        ui,
        p,
        if ed.custom_theme.is_some() {
            "Type a colour as six hex digits. Changes are saved as you make them, \
             in a file of their own, so there is nothing to click."
        } else {
            "Pick New theme above to make a copy you can edit. The two that ship \
             with Umber are compiled into it, so a change written here would \
             vanish at the next update."
        },
    );
}

/// What the editor's heading line asked for. At most one per frame, since
/// acting on any of them changes what the rest of the line was drawn from.
enum Request {
    Confirm,
    Delete,
    Export,
    Import,
}

fn act_on(request: Request, state: &mut Themes, ed: &mut Editor) {
    match request {
        Request::Confirm => state.confirming = ed.custom_theme.as_ref().map(|t| t.id.clone()),
        Request::Delete => delete_theme(state, ed),
        Request::Export => export_theme(state, ed),
        Request::Import => import_theme(state, ed),
    }
}

fn delete_theme(state: &mut Themes, ed: &mut Editor) {
    let Some(id) = ed.custom_theme.as_ref().map(|t| t.id.clone()) else {
        return;
    };
    if write_theme(state, ed, "Could not delete the theme", |library| {
        library.remove(&id)
    })
    .is_none()
    {
        return;
    }
    // Back to the built-in it was made from, which is what `UiState::theme`
    // has been holding all along.
    ed.custom_theme = None;
    state.confirming = None;
    prefs::mark_dirty();
    state.refill(ed);
}

fn export_theme(state: &mut Themes, ed: &mut Editor) {
    let (Some(library), Some(theme)) = (state.library().cloned(), ed.custom_theme.clone()) else {
        return;
    };
    let Some(path) = crate::filedialog::FileDialog::new()
        .set_title("Export theme")
        .add_filter("Umber theme", &[themelib::EXTENSION])
        // The *id*, not the display name: an id is already a filename, and a
        // name may hold a separator or a colon, which is a file dialog opened
        // on a path nobody meant. `palettelib::export`'s rule.
        .set_file_name(format!("{}.{}", theme.id, themelib::EXTENSION))
        .save_file()
    else {
        return;
    };
    if let Err(e) = library
        .export(&theme.id, &path)
        .map_err(|e| e.to_string())
        .and_then(|()| crate::filedialog::deliver(&path))
    {
        ed.notice = Some(Notice {
            title: "Could not export the theme".to_owned(),
            lines: vec![e.to_string()],
        });
    }
}

fn import_theme(state: &mut Themes, ed: &mut Editor) {
    let Some(paths) = crate::filedialog::FileDialog::new()
        .set_title("Import themes")
        .add_filter("Umber theme", &[themelib::EXTENSION])
        .pick_files()
    else {
        return;
    };
    // Written to directly rather than through `write_theme`, because that
    // raises a notice per failure and this loop has to end with **one**: a
    // folder of themes may hold a file that reads, one that lost lines and one
    // that will not open at all, and a notice per file that the next file
    // overwrites is the same as no notice for everything before it.
    let Ok(library) = &mut state.store else {
        ed.notice = Some(Notice {
            title: "Could not import".to_owned(),
            lines: vec![state.why_not().to_owned()],
        });
        return;
    };
    let library = std::sync::Arc::make_mut(library);
    let mut lines = Vec::new();
    let mut failed = false;
    let mut added = None;
    for path in &paths {
        match library.import(path) {
            Ok((id, skipped)) => {
                if skipped > 0 {
                    // An import that loses something must say so —
                    // `docimport`'s rule. A line Umber could not read is a
                    // colour that came out of the base theme instead.
                    lines.push(format!(
                        "{}: {skipped} line(s) could not be read, so those colours \
                         came from the theme it names as its base.",
                        crate::filedialog::shown(path)
                    ));
                }
                added = Some(id);
            }
            Err(e) => {
                failed = true;
                // Named, because not every error carries the path — a library
                // that filled part way through a batch would otherwise repeat
                // one identical sentence with nothing to say which file it was
                // about.
                lines.push(format!("{}: {e}", crate::filedialog::shown(path)));
            }
        }
    }
    let any = added.is_some();
    if let Some(id) = added
        && let Some(theme) = state
            .library()
            .and_then(|library| library.get(&id).cloned())
    {
        use_custom(ed, &theme);
        state.refill(ed);
    }
    if !lines.is_empty() {
        ed.notice = Some(Notice {
            // Both halves are reachable in one go, so the title says which of
            // the two happened rather than only the last — `palettelib`'s
            // wording and its reasoning.
            title: match (any, failed) {
                (true, true) => "Imported some, with notes".to_owned(),
                (true, false) => "Imported, with notes".to_owned(),
                (false, _) => "Could not import".to_owned(),
            },
            lines,
        });
    }
}

fn rename_theme(state: &mut Themes, ed: &mut Editor) {
    let Some(id) = ed.custom_theme.as_ref().map(|t| t.id.clone()) else {
        return;
    };
    let typed = state.name.trim().to_owned();
    if ed.custom_theme.as_ref().is_some_and(|t| t.name == typed) {
        return;
    }
    if write_theme(state, ed, "Could not rename the theme", |library| {
        library.rename(&id, &typed)
    })
    .is_none()
    {
        return;
    }
    // Back out of the library rather than out of what was typed: `rename`
    // numbers a name something else already has, and the field has to show what
    // was actually stored — otherwise it would sit there reading "Graphite"
    // beside a card labelled "Graphite 2".
    if let Some(stored) = state
        .library()
        .and_then(|library| library.get(&id).cloned())
    {
        state.name = stored.name.clone();
        ed.custom_theme = Some(stored);
    }
}

/// A heading over a group of tokens.
fn token_heading(ui: &mut egui::Ui, p: &Palette, title: &str) {
    ui.label(
        egui::RichText::new(title)
            .size(9.5)
            .color(p.text_dim.gamma_multiply(0.8))
            .strong(),
    );
}

/// One palette entry: a chip of the colour, its name, and its hex — typed into
/// where the theme is the user's own, read where it is built in.
fn token_row(
    ui: &mut egui::Ui,
    p: &Palette,
    ed: &mut Editor,
    state: &mut Themes,
    token: Token,
    editable: bool,
) {
    // The token's place in the buffer table — see [`token_slot`] for why `None`
    // is unreachable and why it still falls through to the read-only readout
    // rather than to slot zero. Read once and shared by the chip and the field,
    // so the two controls on this row cannot end up gated on different answers
    // to the same question.
    let at = token_slot(state, token);
    let colour = ed.palette().token(token);
    ui.horizontal(|ui| {
        // The chip is a control where the theme is the user's own, and a
        // reading where it is built in. Not drawn disabled: a chip is a
        // *colour*, so the only way to dim it would be to show a colour the
        // theme does not have — which is the one thing this pane must never do.
        // A built-in's chip is therefore hover-only, exactly as its hex is a
        // label rather than a field, and the two say the same thing by being
        // the same shape they always were.
        // The same gate the hex field below uses and the same one
        // `token_picker` applies, plus the library being writable. A chip that
        // opened a picker the picker would then decline is a control that does
        // nothing; one that opened a picker whose caption promises the theme
        // saves itself, over a library that cannot be written, is worse — it is
        // a control that lies. `new_theme_card` draws itself from the same
        // reading.
        let opens = editable && at.is_some() && state.writable();
        let (chip, chip_response) = ui.allocate_exact_size(
            egui::Vec2::splat(18.0),
            if opens {
                Sense::click()
            } else {
                Sense::hover()
            },
        );
        let painter = ui.painter();
        painter.rect_filled(chip, 4.0, colour);
        painter.rect_stroke(
            chip,
            4.0,
            Stroke::new(1.0, p.popover_border),
            egui::StrokeKind::Inside,
        );
        if opens {
            if chip_response
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text("Choose this colour on the wheel")
                .clicked()
            {
                // **Opening the picker abandons what was half-typed**, exactly
                // as Escape does, and putting the readout back here is the
                // whole of it. Two things go wrong otherwise, and both are
                // silent. This chip is clickable, so egui surrenders the
                // field's caret inside the field's *own* interact and
                // `lost_focus` is not reported until the next frame — by which
                // time `token_picker` has already normalised `state.hex[at]` to
                // the colour the palette holds, so a `#C08` in the buffer is
                // gone with nothing said. And if it were *not* overwritten, the
                // next frame's blur would apply that stale buffer straight over
                // the colour the wheel had just been opened to choose, which is
                // the bug `paint_colour` records one door over.
                //
                // Before the field is drawn, because the field is drawn from
                // this buffer a few lines below.
                if let Some(at) = at {
                    state.hex[at] = themelib::hex(colour);
                }
                // Seeded here and only here. `Picking::hsv` is the picker's
                // state from now on — see its own docs for why re-deriving it
                // from the token each frame would lose the hue.
                state.picking = Some(Picking {
                    token,
                    hsv: hsv_of(colour),
                    unsaved: false,
                });
            }
        } else {
            chip_response.on_hover_text(if !editable {
                "Built-in themes cannot be edited. New theme copies this one."
            } else if !state.writable() {
                // Never invented wording: it is what the library reported.
                state.why_not()
            } else {
                "This colour cannot be edited"
            });
        }
        ui.add_space(metrics::BUTTON_GAP);
        ui.label(
            egui::RichText::new(token.label())
                .size(text::SMALL)
                .color(p.text_muted),
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            // `token_slot` has already made the length check that is the third
            // line of defence, after `refill` always filling the whole table
            // and `Token::ALL` being what this loop walks — it is made because
            // the alternative failure is an index panic on the *drawing path*,
            // which is the worst place in the application to put one.
            // `Palette::link_colour`'s modulo is the same argument.
            let Some(at) = at.filter(|_| editable) else {
                ui.label(
                    egui::RichText::new(themelib::hex(colour))
                        .monospace()
                        .size(text::TINY)
                        .color(p.text),
                );
                return;
            };
            let field = inset_field(
                ui,
                p,
                // Per token, so a row's field keeps its identity whatever else
                // the page draws around it.
                egui::Id::new(("theme-token-field", token.id())),
                &mut state.hex[at],
                HEX_FIELD,
                FontId::monospace(text::TINY),
            );
            // Applied live once six digits are in, and on losing focus for any
            // form the parser takes. Both halves are wanted and neither alone
            // does: applying on every keystroke would paint the interface in
            // `#CC0088` on the way to `#C08A4E`, because three digits are a
            // legal short hex; applying only on blur would mean a colour cannot
            // be judged against the interface it is for while it is being
            // typed, which is the whole point of a theme editor.
            let body = state.hex[at].trim().trim_start_matches('#');
            if field.changed() && body.len() == 6 {
                set_token(ed, state, token, at);
            }
            // **Escape abandons what is half-typed, and it takes reading the
            // key here to know that it did.** egui's default `EventFilter` has
            // `escape: false`, so `Focus::begin_pass` drops the caret *before*
            // this `TextEdit` is drawn: the field then reports an ordinary
            // `lost_focus` and this line used to apply the buffer, so Escape
            // over a half-typed `#C08` painted `#CC0088` into the theme and
            // wrote it to disk. There is nothing on the field to tell that blur
            // from a click elsewhere.
            //
            // What there is, is the key itself. `egui::Modal` consumes Escape
            // in `should_close`, which runs *after* its content — so while this
            // row is being drawn the event is still in the input, and reading
            // it is honest rather than a race. Read and not consumed: the
            // settings dialog closing on Escape is the other half of the same
            // keystroke and stays.
            //
            // What this does **not** claim: a complete six-digit hex has
            // already been applied live by the branch above, and Escape does not
            // take it back. That is deliberate — applying live is what lets a
            // colour be judged against the interface it is for — and the
            // recorded defect was the half-typed one.
            let escaped = ui.input(|i| i.key_pressed(egui::Key::Escape));
            // On the way out, a field that will not read goes back to the
            // colour that is actually there. While it has the caret it is what
            // somebody is typing and must be left alone; once it does not, it
            // is a *readout*, and a readout saying `rebeccapurple` beside a
            // chip that is `#111214` is the control that lies.
            if field.lost_focus() && (escaped || !set_token(ed, state, token, at)) {
                state.hex[at] = themelib::hex(ed.palette().token(token));
            }
        });
    });
}

/// Put what was typed into the theme in hand, and write it out. Answers whether
/// it read as a colour at all.
fn set_token(ed: &mut Editor, state: &mut Themes, token: Token, at: usize) -> bool {
    let Some(colour) = themelib::parse_hex(&state.hex[at]) else {
        // Nothing is applied and nothing is refused: while the field has the
        // caret it keeps what was typed so it can be corrected, and the palette
        // keeps the colour it had. A theme that quietly took black for a
        // misread line would be a theme with an invisible interface in it. The
        // caller is what puts the readout back on the way out.
        return false;
    };
    // The blur after a keystroke that already landed answers `false` here, and
    // no file is written: a second write for no change.
    if hold_token(ed, state, token, at, colour) {
        save_theme_in_hand(ed, state);
    }
    true
}

/// How wide the token picker's content is, inside its own margins.
///
/// Comfortably past the 176 `colorpicker` clamps the wheel to, so the wheel is
/// the size it is in the Colour panel rather than a squeezed copy of it — a
/// narrower modal would silently draw a smaller wheel than the one the same
/// artist paints with. The rest of the width goes to the things that fill it:
/// the harmony swatch row, and the relation dropdown, whose longest label is
/// "Split complementary".
///
/// A local figure rather than one in `theme::metrics`, like [`WIDTH`] and
/// [`RAIL_WIDTH`] beside it: the design has no such modal, so this is not one
/// of its fixed sizes.
const TOKEN_PICKER_WIDTH: f32 = 216.0;

/// An interface colour as the picker's own state.
///
/// The one direction that is lossy in a way worth naming: a token near grey has
/// a hue that means almost nothing, and an exactly grey one has none at all and
/// comes back as red. That is why this is called once, when the picker opens,
/// and never again while it is open — see [`Picking::hsv`].
fn hsv_of(colour: Color32) -> umber_core::Hsv {
    umber_core::Color::from_srgb_u8(colour.r(), colour.g(), colour.b(), 255).to_hsv()
}

/// The picker's state back as an interface colour.
///
/// `colorpicker`'s own, not a second copy of it: that module already turns an
/// HSV into the colour egui paints the wheel with, and a wrapper here would be
/// a second `to_srgb_u8` to keep in step with it. The inverse of [`hsv_of`],
/// and exact in both directions —
/// `opening_the_picker_on_a_colour_and_closing_it_moves_nothing`.
fn colour_of(hsv: umber_core::Hsv) -> Color32 {
    crate::colorpicker::hsv_colour(hsv.h, hsv.s, hsv.v)
}

/// Whether the theme file should be written this frame.
///
/// A pure function so the rule can be checked without a window, which is the
/// division `gesture::press` and `sysclip::decide` keep — and it is worth
/// having as one, because the failure it prevents is invisible: a write per
/// frame of a hue drag looks and behaves exactly like a write per gesture.
///
/// `closing` is not redundant with `!gesturing`, and the reason is not the
/// obvious one. Every close route reports on a *release*, so on a Done click or
/// a click outside the pointer is already up. What it is there for is
/// **Escape**, which can arrive with a button still held — press on the hue
/// ring, drag, and hit Escape without letting go. Without this term the picker
/// would be gone with the colour applied to the palette and never written.
fn should_write_theme(unsaved: bool, closing: bool, gesturing: bool) -> bool {
    unsaved && (closing || !gesturing)
}

/// Umber's own colour picker, over one palette token.
///
/// **It is the picker, not a picker.** `colorpicker::show` is what the Colour
/// panel draws, with this artist's mode, wheel shape, rotation, corner swap,
/// angle and harmony relation — one instrument, set up once. That is the
/// opposite of the decision `colorpicker::show_sliders` records for the New
/// document and Export dialogs, and the difference is that those two draw no
/// control for any of those settings, so a change made through them would be
/// invisible where it was made and unreachable afterwards. This draws all of
/// them, including the mode switch, so every setting it can move has somewhere
/// on this very dialog to be moved back.
///
/// What it deliberately does *not* share is the colour. `Editor::hsv` is the
/// paint in the artist's hand; the token being mixed is a different colour
/// entirely, and routing it through that field would repaint the canvas brush
/// every time somebody adjusted a border.
///
/// **Live to the palette, and to the file only once the pointer is free.** The
/// interface repaints in the colour under the pointer, which is the whole point
/// of mixing a theme against the thing it is for; a `ThemeLibrary` write reaches
/// the disk immediately, so writing at the same rate would be a file write per
/// frame of a hue drag. There is no Cancel and no Save, which is the rule
/// [`theme_editor`] already lives by: every control on this page writes itself
/// out. That is also what makes leaving the page mid-edit safe — reaching
/// another page takes a pointer release, and a release is what writes.
///
/// **A modal inside a modal is one frame behind, in both directions**, and
/// that is egui's and not ours. `Memory::top_modal_layer` is the *previous*
/// frame's reading, so on the frame this opens it is not yet the top modal and
/// an Escape arriving on that very frame would close the settings dialog
/// instead; and on the frame after it closes, `top_modal_layer` still names a
/// layer nothing draws, so a second Escape pressed immediately is swallowed
/// rather than closing the dialog. Both need a keystroke inside one frame of a
/// click, neither damages anything, and neither is fixable from here without
/// keeping a modal drawn that has been dismissed. Recorded so the next person
/// to see it knows it is not this module's bug.
fn token_picker(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor, state: &mut Themes) {
    let Some(mut picking) = state.picking else {
        return;
    };
    let Some(at) = token_slot(state, picking.token) else {
        // The buffer has not been filled, or the token is not in `Token::ALL`.
        // Neither is reachable from the pane, and dropping the picker is the
        // one answer that cannot write a colour into the wrong row.
        state.picking = None;
        return;
    };

    let mut done = false;
    let response = egui::Modal::new(egui::Id::new("theme-token-colour"))
        // **No second backdrop.** `egui::Modal` paints `from_black_alpha(100)`
        // over the whole window by default, and the settings dialog has already
        // painted one — so a nested modal at the default would put the
        // interface at 37% and the dialog it sits on at 61%, which is precisely
        // the interface this picker exists to judge a colour against. It is
        // still a modal in every way that matters: the backdrop is what makes
        // clicking outside close it, and it goes on refusing input to
        // everything under it whether or not it is painted.
        .backdrop_color(Color32::TRANSPARENT)
        .frame(
            Frame::NONE
                // `popover`, not `window`: with no backdrop between them the
                // settings dialog behind is at full brightness, so a fill
                // matching it would leave a 1px border doing all the work of
                // saying where one ends and the other begins.
                .fill(p.popover)
                .stroke(Stroke::new(1.0, p.popover_border))
                .corner_radius(CORNER)
                .inner_margin(Margin::symmetric(14, 12)),
        )
        .show_fitted(ui.ctx(), |ui| {
            ui.set_width(TOKEN_PICKER_WIDTH);
            // The token's name, and it is load-bearing rather than decoration:
            // `Modal` anchors its area to the centre of the window, so this may
            // well be sitting over the very row whose chip was clicked. The
            // heading is then the only thing saying which colour is being
            // mixed.
            ui.label(
                egui::RichText::new(picking.token.label())
                    .size(text::CONTROL)
                    .color(p.text_strong)
                    .strong(),
            );
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new("The theme changes as you choose. It saves itself.")
                    .size(text::TINY)
                    .color(p.text_dim),
            );
            ui.add_space(10.0);

            crate::panels::picker_mode_switch(ui, p, ed);
            ui.add_space(8.0);

            // The Colour panel's own body, over this token's colour instead of
            // the artist's — one statement of "draw the picker and keep what it
            // was set to", not a copy of it. See `panels::picker_with_settings`.
            crate::panels::picker_with_settings(ui, p, ed, &mut picking.hsv);

            ui.add_space(10.0);
            // Inside a `horizontal`: a bare right-to-left layout claims the
            // whole remaining height of the `Ui` it is in, which on a short
            // modal stretches it to the height of the window.
            ui.horizontal(|ui| {
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    // One button, and it says Done rather than Save: the colour
                    // is already applied and already written. A Save here would
                    // be the control that does nothing new, which is the same
                    // one `theme_editor` refuses at the top of this box.
                    if controls::text_button(ui, p, "Done", false, true).clicked() {
                        done = true;
                    }
                });
            });
        });

    // The palette first, every frame, so the interface is drawn in the colour
    // the pointer is over.
    if hold_token(ed, state, picking.token, at, colour_of(picking.hsv)) {
        picking.unsaved = true;
    }

    let close = done || response.should_close();
    // And the disk once the gesture is over. A button still held is a gesture
    // still going — the pointer's own state rather than egui's "is a widget
    // being interacted with", which is behind a private accessor and is not
    // the reading that matters anyway: what the write waits for is the hand
    // coming off the rail. The rule itself is [`should_write_theme`], so it can
    // be checked without a window.
    let gesturing = ui.ctx().input(|i| i.pointer.any_down());
    if should_write_theme(picking.unsaved, close, gesturing) {
        save_theme_in_hand(ed, state);
        picking.unsaved = false;
    }
    state.picking = (!close).then_some(picking);
}

/// Where a token's typed hex lives in [`Themes::hex`], if the buffer is filled.
///
/// `None` is unreachable in the pane — every token drawn comes out of
/// `TokenGroup::tokens`, which is a filter over `Token::ALL` — and every caller
/// falls through to doing nothing rather than to slot zero, because writing
/// *Backdrop's* buffer would be a control silently editing the wrong colour.
/// The length check is the third line of defence after `refill` always filling
/// the whole table, and it is here because the alternative failure is an index
/// panic on the drawing path.
fn token_slot(state: &Themes, token: Token) -> Option<usize> {
    (state.hex.len() == Token::ALL.len())
        .then(|| Token::ALL.iter().position(|t| *t == token))
        .flatten()
}

/// Put a colour on the theme in hand and normalise the readout to match.
/// Answers whether the palette actually moved.
///
/// **It writes no file**, and that split is the whole reason it is its own
/// function: the hex field wants a write per accepted keystroke, and the colour
/// picker wants the interface repainted on every frame of a hue drag and the
/// disk touched once at the end of it. Both want exactly this.
fn hold_token(
    ed: &mut Editor,
    state: &mut Themes,
    token: Token,
    at: usize,
    colour: Color32,
) -> bool {
    let Some(theme) = ed.custom_theme.as_mut() else {
        return false;
    };
    // Normalised back into the field either way, so `#fff` becomes `#FFFFFF`
    // once it has been taken — which is also what says it was taken.
    state.hex[at] = themelib::hex(colour);
    if theme.palette.token(token) == colour {
        return false;
    }
    theme.palette.set_token(token, colour);
    true
}

/// Write the theme in hand out, and say so where it could not be written.
fn save_theme_in_hand(ed: &mut Editor, state: &mut Themes) {
    let Some(stored) = ed.custom_theme.clone() else {
        return;
    };
    write_theme(state, ed, "Could not save the theme", |library| {
        library.save(stored)
    });
}

/// The design's four accent options.
///
/// Live: `Palette::with_accent` re-hues a theme without duplicating it, so this
/// is one field rather than four more palettes to keep in step.
fn accent_choice(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    ui.horizontal(|ui| {
        ui.label(
            egui::RichText::new("Accent")
                .size(text::SMALL)
                .color(p.text_muted),
        );
        ui.add_space(6.0);
        for accent in Accent::ALL {
            let (rect, response) = ui.allocate_exact_size(egui::Vec2::splat(18.0), Sense::click());
            let chosen = accent == ed.ui.accent;
            let painter = ui.painter();
            // The swatch shows the accent as it will look on the theme being
            // used, not the design's dark-theme value: on Paper the accents are
            // darkened, and a swatch that ignored that would advertise a colour
            // the interface never shows.
            painter.circle_filled(rect.center(), 8.0, accent.ink(ed.ui.theme));
            if chosen {
                painter.circle_stroke(rect.center(), 10.0, Stroke::new(1.5, p.text_strong));
            } else if response.hovered() {
                painter.circle_stroke(rect.center(), 10.0, Stroke::new(1.0, p.text_dim));
            }
            if response.clicked() && ed.ui.accent != accent {
                ed.ui.accent = accent;
                prefs::mark_dirty();
            }
            let _ = response.on_hover_text(accent.label());
        }
    });
}

// ---------------------------------------------------------------------------
// Shortcuts
// ---------------------------------------------------------------------------

/// What the shortcuts pane is in the middle of.
///
/// Kept in egui's temporary store rather than in `Editor` because it is
/// interaction state of one dialog, not state of the document or the workspace:
/// nothing outside this file has any use for it, and it should not survive the
/// dialog being closed.
#[derive(Clone, Default)]
struct Editing {
    /// The binding currently listening for a key: which action, and which of
    /// its bindings — `None` for a new one being added.
    listening: Option<(Action, Option<usize>)>,
    /// Why the last key press was refused. Cleared by the next one.
    refused: Option<&'static str>,
    /// The design's action search.
    query: String,
}

/// What a row asked for this frame. At most one, since acting on it rebuilds
/// the table the rest of the loop is reading.
enum RowRequest {
    /// Listen for a chord for the nth binding, or for a new one.
    Listen(Option<usize>),
    /// Drop the nth binding.
    Clear(usize),
    /// Put this action's factory bindings back.
    Reset,
}

fn editing_id() -> egui::Id {
    egui::Id::new("settings-shortcut-editing")
}

fn store_editing(ctx: &egui::Context, editing: Editing) {
    // Dispatch to the canvas is suspended for exactly as long as a field is
    // listening — otherwise pressing B to bind it would also select the brush,
    // and Ctrl+Z would undo the last stroke on the way past.
    shortcuts::set_capturing(editing.listening.is_some());
    ctx.data_mut(|d| d.insert_temp(editing_id(), editing));
}

/// Abandon whatever the shortcuts pane was in the middle of.
///
/// Called on every frame the pane is not in front, including every frame the
/// dialog is shut — so it returns as early as it can rather than taking egui's
/// data lock twice for nothing.
fn stop_listening(ctx: &egui::Context) {
    let Some(editing) = ctx.data(|d| d.get_temp::<Editing>(editing_id())) else {
        return;
    };
    if editing.listening.is_some() {
        shortcuts::set_capturing(false);
    }
    ctx.data_mut(|d| d.remove::<Editing>(editing_id()));
}

fn shortcuts_pane(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    let mut bindings = shortcuts::published();
    let mut editing = ui
        .ctx()
        .data_mut(|d| d.get_temp::<Editing>(editing_id()).unwrap_or_default());
    let mut changed = false;
    let mut keymap = None;

    // 1. Anything the user typed since the last frame.
    if let Some((action, nth)) = editing.listening {
        let at = nth.and_then(|n| shortcuts::slot_of(&bindings, action, n));
        match controls::capture(ui) {
            Some(Captured::Cancelled) => {
                editing.listening = None;
                editing.refused = None;
            }
            Some(Captured::Rejected(why)) => editing.refused = Some(why),
            Some(Captured::Chord(chord)) => {
                editing.listening = None;
                editing.refused = None;
                // Whatever else holds the chord keeps it. The clash is drawn on
                // both rows instead — flagged, never silently dropped.
                shortcuts::bind(&mut bindings, action, at, chord);
                changed = true;
            }
            None => {}
        }
    }

    // 2. Header row: search, and the preset controls the design shows.
    ui.horizontal(|ui| {
        ui.scope(|ui| {
            ui.set_width(300.0);
            controls::search_field(ui, p, &mut editing.query, "Search actions");
        });
        // Right to left, so Export goes on first to end up on the right —
        // reading Import then Export, as the design has them. `button_row` is
        // what carries the gap; see its docs for why the row starts at zero.
        controls::button_row(ui, |ui| {
            if controls::text_button(ui, p, "Export", false, true)
                .on_hover_text("Write every shortcut to a file you can carry to another machine")
                .clicked()
            {
                keymap = Some(KeymapRequest::Export);
            }
            if controls::text_button(ui, p, "Import", false, true)
                .on_hover_text("Read a keymap written here or on another machine")
                .clicked()
            {
                keymap = Some(KeymapRequest::Import);
            }
        });
    });
    if let Some(why) = editing.refused {
        ui.add_space(4.0);
        controls::banner(ui, p, why, |_| {});
    }
    ui.add_space(8.0);

    // 3. The list.
    let query = editing.query.trim().to_lowercase();
    let mut request: Option<(Action, RowRequest)> = None;
    // The list is drawn whole, inside the pane's own scroll area, rather than
    // scrolling within itself. This is the longest content in the dialog and it
    // used to carry a nested scroll area sized from the space left over — which
    // is a second thing deciding how tall the dialog is, and a wheel that means
    // two different things depending on which pixel it is over. One scroll area
    // per dialog; the frame here is a border round the rows and nothing more.
    Frame::NONE
        .fill(p.window)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(metrics::RADIUS_LARGE)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let mut current = "";
            let mut any = false;
            for action in Action::ALL {
                if !query.is_empty()
                    && !action.label().to_lowercase().contains(&query)
                    && !action.category().to_lowercase().contains(&query)
                {
                    continue;
                }
                any = true;
                let category = action.category();
                if category != current {
                    current = category;
                    category_heading(ui, p, category);
                }
                if let Some(row) = shortcut_row(ui, p, &bindings, action, &editing) {
                    request = Some((action, row));
                }
            }
            if !any {
                Frame::NONE
                    .inner_margin(Margin::symmetric(14, 12))
                    .show(ui, |ui| {
                        controls::note(ui, p, "No command matches that.");
                    });
            }
        });

    // 4. Whatever the list asked for.
    if let Some((action, row)) = request {
        match row {
            RowRequest::Listen(nth) => {
                editing.listening = Some((action, nth));
                editing.refused = None;
            }
            RowRequest::Clear(nth) => {
                if let Some(index) = shortcuts::slot_of(&bindings, action, nth) {
                    shortcuts::remove(&mut bindings, index);
                    changed = true;
                }
            }
            RowRequest::Reset => {
                shortcuts::reset_action(&mut bindings, action);
                changed = true;
            }
        }
    }

    ui.add_space(8.0);
    ui.horizontal(|ui| {
        let clashes = shortcuts::shadowed(&bindings).len();
        controls::note(
            ui,
            p,
            &if clashes == 0 {
                "Space and Escape cannot be bound. Space pans while you draw, and \
                 turns the view with Shift. Escape is what cancels a rebind."
                    .to_string()
            } else if clashes == 1 {
                "One key does two things. The command listed first wins.".to_string()
            } else {
                format!("{clashes} keys each do two things. The command listed first wins.")
            },
        );
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let all_default = Action::ALL
                .into_iter()
                .all(|a| shortcuts::is_default(&bindings, a));
            if controls::text_button(ui, p, "Restore defaults", false, !all_default)
                .on_hover_text(if all_default {
                    "Every shortcut is already at its default."
                } else {
                    "Put every shortcut back the way it shipped."
                })
                .clicked()
            {
                bindings = shortcuts::defaults();
                changed = true;
            }
        });
    });

    // 5. The file dialogs, last: both block, and `rfd` opening a window in the
    //    middle of the pane's own body would leave half of it drawn against a
    //    binding table the other half no longer agrees with.
    match keymap {
        Some(KeymapRequest::Export) => export_keymap(&bindings, ed),
        Some(KeymapRequest::Import) => {
            if let Some(imported) = import_keymap(&bindings, ed) {
                bindings = imported;
                changed = true;
            }
        }
        None => {}
    }

    if changed {
        shortcuts::publish(bindings);
        prefs::mark_dirty();
    }
    store_editing(ui.ctx(), editing);
}

/// What the Shortcuts header's pair asked for. At most one per frame, since
/// either opens a blocking file dialog.
enum KeymapRequest {
    Export,
    Import,
}

/// Write every shortcut to a file.
///
/// `export_theme`'s shape, and `palettelib::export`'s rule that a *suggested*
/// name is built from something that is already a filename. There is no id here
/// to borrow, so the name is a constant: nothing about a keymap identifies whose
/// it is.
///
/// **The write is atomic, through `docformat::write_encoded`.** A plain
/// `fs::write` that dies halfway leaves a truncated keymap where the artist's
/// keymap was, which is the failure a temporary neighbour and a rename exist to
/// prevent — and the two other export-to-a-chosen-path routes in Umber,
/// `themelib::export` and `PaletteLibrary::export`, both already answer it. This
/// borrows the document writer's one rather than adding a third copy of
/// temp-and-rename; what it saves is a keymap rather than a document, but the
/// guarantee wanted is exactly the one that function is.
fn export_keymap(bindings: &[shortcuts::Binding], ed: &mut Editor) {
    let Some(path) = crate::filedialog::FileDialog::new()
        .set_title("Export shortcuts")
        .add_filter("Umber keymap", &[shortcuts::KEYMAP_EXTENSION])
        .set_file_name(format!("umber.{}", shortcuts::KEYMAP_EXTENSION))
        .save_file()
    else {
        return;
    };
    let keymap = shortcuts::to_keymap(bindings);
    if let Err(e) = umber_core::docformat::write_encoded(&path, keymap.as_bytes())
        .map_err(|e| e.to_string())
        .and_then(|()| crate::filedialog::deliver(&path))
    {
        ed.notice = Some(Notice {
            title: "Could not export the shortcuts".to_owned(),
            lines: vec![e.to_string()],
        });
    }
}

/// Read a keymap over the bindings in force, and say what it cost.
///
/// Answers `None` where nothing was changed, which is every refusal *and* a
/// cancelled dialog — so the caller cannot publish a table that was never built.
/// Every other route out raises a notice: **an import that loses something must
/// say so**, and the one thing that is not a loss but still has to be said is a
/// key the file has given to two commands.
fn import_keymap(over: &[shortcuts::Binding], ed: &mut Editor) -> Option<Vec<shortcuts::Binding>> {
    let path = crate::filedialog::FileDialog::new()
        .set_title("Import shortcuts")
        .add_filter("Umber keymap", &[shortcuts::KEYMAP_EXTENSION])
        .pick_file()?;
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) => {
            ed.notice = Some(Notice {
                title: "Could not import the shortcuts".to_owned(),
                lines: vec![format!("{}: {e}", crate::filedialog::shown(&path))],
            });
            return None;
        }
    };
    let Some(keymap) = shortcuts::read_keymap(&text, over) else {
        ed.notice = Some(Notice {
            title: "Could not import the shortcuts".to_owned(),
            lines: vec![format!(
                "{} names no command Umber knows, so it is not a keymap.",
                crate::filedialog::shown(&path)
            )],
        });
        return None;
    };

    // Not a loss, and it still has to be said: the file may bind one key to two
    // commands, or bind a key that a command it did not mention already holds.
    // Both are kept, exactly as they are when somebody types a clash into a row.
    //
    // **The sentence must not promise a mark**, and the first draft did.
    // `shadowed` compares chords alone, so it also counts a key one command
    // holds twice — and `clashes_with` filters that case out, so the row draws
    // no badge for it. It also cannot tell a clash the import made from one the
    // table already had, which is why the wording is not "now".
    let clashes = shortcuts::shadowed(&keymap.bindings).len();
    // One table rather than five near-identical blocks: the five sentences are
    // one notice and read as one, and a sixth counter on `Keymap` cannot be
    // added without a row here — which is the "forgotten at the sixth" failure
    // written out in advance rather than discovered.
    let lines: Vec<String> = [
        (
            keymap.unknown_actions,
            "One line names a command this Umber does not have, and was skipped.",
            "lines name commands this Umber does not have, and were skipped.",
        ),
        (
            keymap.unreadable_chords,
            "One line names a key Umber could not read, so that command kept the \
             shortcut it had.",
            "lines name keys Umber could not read, so those commands kept the \
             shortcuts they had.",
        ),
        (
            keymap.unreadable_lines,
            "One line was not a shortcut at all and was skipped.",
            "lines were not shortcuts at all and were skipped.",
        ),
        (
            keymap.untouched,
            "One command is not in the file and kept the shortcut it had.",
            "commands are not in the file and kept the shortcuts they had.",
        ),
        (
            clashes,
            "One key is bound to two commands. The command listed first wins.",
            "keys are each bound to two commands. The command listed first wins.",
        ),
    ]
    .into_iter()
    .filter(|(count, _, _)| *count > 0)
    .map(|(count, one, many)| plural(count, one, many))
    .collect();

    if !lines.is_empty() {
        ed.notice = Some(Notice {
            title: "Imported, with notes".to_owned(),
            lines,
        });
    }
    Some(keymap.bindings)
}

/// One of two sentences, with the count in front of the second.
///
/// The singular is written out rather than assembled, because "1 lines" is the
/// tell that nobody read the message they were shown.
fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        one.to_owned()
    } else {
        format!("{count} {many}")
    }
}

/// The design's section rule: small, wide-tracked, upper case.
///
/// egui cannot letter-space a run of text, so the tracking is done by hand —
/// the alternative, dropping it, loses the one thing that separates a heading
/// from a very dim row.
fn category_heading(ui: &mut egui::Ui, p: &Palette, name: &str) {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 26.0), Sense::hover());
    let font = FontId::proportional(10.0);
    let painter = ui.painter();
    let colour = p.text_dim.gamma_multiply(0.75);

    let mut x = rect.left() + 14.0;
    for ch in name.to_uppercase().chars() {
        let glyph = ch.to_string();
        let width = painter
            .layout_no_wrap(glyph.clone(), font.clone(), colour)
            .size()
            .x;
        painter.text(
            egui::pos2(x, rect.center().y),
            Align2::LEFT_CENTER,
            glyph,
            font.clone(),
            colour,
        );
        x += width + 2.0;
    }

    painter.rect_filled(
        Rect::from_min_size(rect.left_bottom(), vec2(rect.width(), 1.0)),
        0.0,
        p.border.gamma_multiply(0.7),
    );
}

/// One action: its name, any clash it has, and the keys bound to it.
fn shortcut_row(
    ui: &mut egui::Ui,
    p: &Palette,
    bindings: &[Binding],
    action: Action,
    editing: &Editing,
) -> Option<RowRequest> {
    let chords = shortcuts::chords_for(bindings, action);
    let listening = |nth: Option<usize>| editing.listening == Some((action, nth));
    let armed = editing.listening.is_some_and(|(a, _)| a == action);
    let mut request = None;

    // The row's rectangle is claimed before anything is drawn into it, because
    // its own hover state decides what goes in — inferring hover from the `Ui`
    // afterwards would report every row below the pointer as hovered, since an
    // unfinished `Ui` still owns the rest of the column.
    const ROW_HEIGHT: f32 = 34.0;
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::hover());
    // `contains_pointer`, never `hovered`. egui stops the hover search at the
    // topmost *interactive* widget under the pointer, so a `Sense::hover()`
    // rectangle allocated before a button inside it reads as not-hovered the
    // moment the pointer is over that button. The buttons below exist only
    // while the row is lit, so `hovered` would make the answer depend on
    // itself: lit, so the `+` is allocated; over the `+`, so not lit; not lit,
    // so no `+`; over the row, so lit — a one-frame oscillation.
    //
    // `contains_pointer` is decided by geometry alone — is the pointer inside
    // this rectangle, in this layer — and the rectangle is allocated
    // unconditionally at a fixed height *before* anything is put in it. So
    // nothing drawn as a consequence of the answer can change the answer. That
    // is the property to keep: taking the union of the row's and the buttons'
    // responses only damps the loop, because the buttons still have to exist
    // to be asked, and testing a response that is itself contested leaves the
    // feedback path in place.
    let hovered = response.contains_pointer();

    let painter = ui.painter();
    if armed {
        painter.rect_filled(rect, 0.0, p.control_active);
    } else if hovered {
        painter.rect_filled(rect, 0.0, p.control);
    }
    // A hairline under every row, as the design has it.
    painter.rect_filled(
        Rect::from_min_size(rect.left_bottom() - vec2(0.0, 1.0), vec2(rect.width(), 1.0)),
        0.0,
        p.border.gamma_multiply(0.7),
    );

    let inner = rect.shrink2(vec2(14.0, 7.0));
    let mut ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(inner)
            .layout(egui::Layout::left_to_right(egui::Align::Center)),
    );
    let ui = &mut ui;

    ui.label(
        egui::RichText::new(action.label())
            .size(text::CONTROL)
            .color(if armed { p.text_strong } else { p.text }),
    );

    // Clashes are named on the row that has them; a clash reported anywhere
    // else is not something the reader can act on.
    let clashing: Vec<&str> = (0..chords.len())
        .filter_map(|n| shortcuts::slot_of(bindings, action, n))
        .flat_map(|i| shortcuts::clashes_with(bindings, i))
        .map(|a| a.label())
        .collect();
    if let Some(first) = clashing.first() {
        controls::conflict_badge(ui, p, &format!("also {first}"));
    }

    // A new binding is captured at the end of the row, where it will land; an
    // action with nothing bound has no cap to replace, so its hint goes there
    // too.
    let hint_at_end = listening(None) || (armed && chords.is_empty());

    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        if hint_at_end {
            controls::capture_hint(ui, p);
        }

        // The design keeps the resting row clean, so the editing buttons appear
        // on hover. Their width is reserved either way, or every keycap would
        // jump sideways under the pointer at the moment the row lit up.
        if hovered {
            let is_default = shortcuts::is_default(bindings, action);
            if controls::icon_button(
                ui,
                p,
                Glyph::Revert,
                !is_default,
                if is_default {
                    "Already the default."
                } else {
                    "Restore the default for this command."
                },
            )
            .clicked()
            {
                request = Some(RowRequest::Reset);
            }
            if controls::icon_button(
                ui,
                p,
                Glyph::Plus,
                true,
                "Add another key for this command.",
            )
            .clicked()
            {
                request = Some(RowRequest::Listen(None));
            }
        } else {
            ui.add_space(46.0);
        }

        if chords.is_empty() {
            if !armed && controls::keycap(ui, p, "not bound", CapState::Unbound, false).clicked {
                request = Some(RowRequest::Listen(Some(0)));
            }
            return;
        }

        // Right-to-left layout places what is added first furthest right, so
        // the caps go on in reverse to read in table order.
        for (nth, chord) in chords.iter().enumerate().rev() {
            if listening(Some(nth)) {
                controls::capture_hint(ui, p);
                continue;
            }
            let clashes = shortcuts::slot_of(bindings, action, nth)
                .is_some_and(|i| !shortcuts::clashes_with(bindings, i).is_empty());
            let state = if clashes {
                CapState::Clashing
            } else {
                CapState::Bound
            };
            let cap = controls::keycap(ui, p, &chord.display(), state, true);
            if cap.cleared {
                request = Some(RowRequest::Clear(nth));
            } else if cap.clicked {
                request = Some(RowRequest::Listen(Some(nth)));
            }
        }
    });

    request
}

// ---------------------------------------------------------------------------
// Storage
// ---------------------------------------------------------------------------

fn storage_footer(ui: &mut egui::Ui, p: &Palette, ed: &mut Editor) {
    // Its own vertical spacing, so what it costs is the three parts
    // `FOOTER_RESERVE` adds up and not those plus whatever gap the enclosing
    // layout happened to be using.
    ui.spacing_mut().item_spacing.y = 0.0;
    let (line, _) = ui.allocate_exact_size(vec2(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(line, 0.0, p.border);
    ui.add_space(FOOTER_GAP);

    let path = prefs::config_path_label();
    ui.horizontal(|ui| {
        ui.add(
            egui::Label::new(
                egui::RichText::new(format!("Saved to {path}"))
                    .size(10.0)
                    .color(p.text_dim),
            )
            .truncate(),
        )
        .on_hover_text(path.as_str());

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if controls::text_button(ui, p, "Restore all settings", false, true)
                .on_hover_text("Put every setting on every tab back to its default.")
                .clicked()
            {
                let defaults = prefs::Prefs::default();
                prefs::apply(&defaults, ui.ctx(), ed);
                stop_listening(ui.ctx());
                prefs::save(&defaults);
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::editor::Editor;
    use crate::theme::ThemeKind;
    use egui::{Rect, pos2};

    /// The panes and the rail, measured in the rectangles the dialog hands
    /// them.
    ///
    /// CPU tests, because this is geometry and needs no device — the preview
    /// below is what says whether the result *looks* right, and these are what
    /// fail the build when it stops being true. Same idiom as
    /// `panels`' `ticking_a_layer_does_not_move_the_layer_list`.
    fn measure(tab: Option<SettingsTab>) -> egui::Vec2 {
        // The General pane draws `undo_section`, which can reach
        // `prefs::set_undo_budget` and therefore the undo budget's
        // process-global. It cannot today — `RawInput::default()` carries no
        // pointer, so nothing is clicked — but a regression that made the row
        // write on every draw would put the recorded 10-in-40 flake back into
        // `the_undo_budget_reaches_the_history_and_back`, from a test that looks
        // entirely unrelated to it. Taking the lock costs nothing and is what
        // `prefs::prefs_lock`'s docs ask of anyone who can reach that global.
        let _serial = prefs::prefs_lock();
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(WIDTH, HEIGHT))),
            ..Default::default()
        };
        let palette = Palette::of(ThemeKind::Graphite);
        let mut ed = Editor::default();
        if let Some(tab) = tab {
            ed.ui.settings_tab = tab;
        }
        // An empty library rather than whatever themes this machine holds. The
        // Themes pane's card row grows by a card per theme, so without this the
        // same measurement is a different measurement on every machine — and it
        // would read the tester's own data directory to take it.
        stage_themes(&ctx, ThemeLibrary::default());
        let given = match tab {
            Some(_) => vec2(WIDTH - RAIL_WIDTH, HEIGHT),
            None => vec2(RAIL_WIDTH, HEIGHT),
        };
        // Three passes and the last is the one read: the first through a fresh
        // context builds the font atlas, and text laid out against a half-built
        // one is not the size it will settle at.
        let mut measured = egui::Vec2::ZERO;
        for _ in 0..3 {
            let _ = ctx.run_ui(input.clone(), |ui| {
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(Rect::from_min_size(pos2(0.0, 0.0), given))
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                match tab {
                    Some(_) => {
                        let mut actions = crate::ui::UiActions::default();
                        pane(&mut child, &palette, &mut ed, &mut actions);
                    }
                    None => rail(&mut child, &palette, &mut ed),
                }
                measured = child.min_rect().size();
            });
        }
        measured
    }

    /// Every pane is the width the dialog handed it, so the dialog is one size
    /// whatever page is in front.
    ///
    /// This was a real bug and the Themes page was the one with it: its token
    /// columns were `(available - GAP) * 0.5` with a `GAP` added after *every*
    /// one instead of between the two, so each line was one gap wider than the
    /// box it was in — and the box, the pane and the modal all grew with it.
    /// The page came out forty points wider than the other three, in a dialog
    /// whose whole point is not changing size as you move between them.
    #[test]
    fn every_settings_pane_is_the_width_it_was_given() {
        let given = WIDTH - RAIL_WIDTH;
        for tab in [
            SettingsTab::General,
            SettingsTab::InputAndPen,
            SettingsTab::Themes,
            SettingsTab::Shortcuts,
            SettingsTab::Performance,
        ] {
            let width = measure(Some(tab)).x;
            assert!(
                width <= given,
                "the {tab:?} pane reported {width} points in a {given}-point column",
            );
        }
    }

    /// What the budget readout says, and what typing it back means.
    ///
    /// The two are one pair, exactly as `NumberRow::bare` and `NumberRow::parse`
    /// are: the field opens on the bare figure the readout was showing, so a
    /// parser that read it in a different unit would turn 8 GB into 8 MB the
    /// moment somebody clicked into the field and out again without typing.
    #[test]
    fn a_budget_typed_back_is_the_budget_that_was_shown() {
        for megabytes in [64u32, 512, 1024, 1536, 4096, 32768] {
            let in_gb = megabytes >= GIGABYTE;
            assert_eq!(
                parse_budget(&budget_bare(megabytes), in_gb),
                Some(megabytes),
                "{megabytes} MB did not survive its own readout",
            );
            assert_eq!(
                parse_budget(&budget_label(megabytes), in_gb),
                Some(megabytes),
                "{megabytes} MB did not survive its own label",
            );
        }
        // A unit written out wins over the one the readout was showing, in both
        // directions. This is the whole reason the tooltip names the form.
        assert_eq!(parse_budget("512 MB", true), Some(512));
        assert_eq!(parse_budget("8gb", false), Some(8192));
        assert_eq!(parse_budget("2.5 GB", false), Some(2560));
        // And a bare figure is read in the unit that was showing, which is what
        // makes "select 8 GB, type 16" mean sixteen gigabytes.
        assert_eq!(parse_budget("16", true), Some(16384));
        assert_eq!(parse_budget("256", false), Some(256));
    }

    /// Opening the budget field and leaving it without typing changes nothing,
    /// including at a figure its own readout cannot say exactly.
    ///
    /// 1100 MB is the case that matters: the readout rounds it to "1.1 GB" and
    /// reading that back is 1126, so a field that applied whatever its buffer
    /// held would move the setting every time somebody clicked into it. Driven
    /// through every rung *and* the figures between them, because a test over
    /// rungs alone passes under a rule that only works on exact gigabytes.
    #[test]
    fn opening_the_budget_field_and_leaving_it_changes_nothing() {
        for held in [64u32, 512, 1000, 1100, 1024, 1536, 3072, 30000, 32768] {
            assert_eq!(
                committed_budget(&budget_bare(held), held),
                None,
                "the bare figure {held} MB opens on moved when nobody typed",
            );
            assert_eq!(
                committed_budget(&budget_label(held), held),
                None,
                "the readout for {held} MB moved when nobody typed",
            );
            // And something actually typed still lands.
            assert_eq!(committed_budget("2048 MB", held), Some(2048));
        }
    }

    /// A figure the rail could not reach is clamped, never refused, and nonsense
    /// leaves the budget exactly as it was.
    ///
    /// The clamp is `prefs::parse_u32`'s rule: somebody typing 999999 is asking
    /// for the largest budget Umber offers rather than for the control to sit
    /// there doing nothing. The refusals are the other half — an empty field, or
    /// a word, must not be read as a number at all, because the value they would
    /// otherwise land on is the floor and that is somebody's undo history gone.
    #[test]
    fn an_out_of_range_budget_is_clamped_and_nonsense_is_refused() {
        assert_eq!(
            parse_budget("999999", false),
            Some(prefs::MAX_UNDO_BUDGET_MB)
        );
        assert_eq!(
            parse_budget("1e30 GB", false),
            Some(prefs::MAX_UNDO_BUDGET_MB),
            "a figure past i64 must saturate rather than wrap",
        );
        assert_eq!(parse_budget("1", false), Some(prefs::MIN_UNDO_BUDGET_MB));
        for refused in ["", "  ", "plenty", "GB", "-4", "NaN", "8 gigs"] {
            assert_eq!(
                parse_budget(refused, false),
                None,
                "{refused:?} was read as a number",
            );
        }
    }

    /// Every rung sits on a whole number of the rail, and the rail's position is
    /// the value's own rather than the nearest rung's.
    ///
    /// The second half is what a typed figure needs: a budget between two rungs
    /// puts the knob between them, so the rail and the figure beside it cannot
    /// disagree about what is set.
    #[test]
    fn every_rung_sits_on_a_whole_number_of_the_budget_rail() {
        for (i, rung) in prefs::UNDO_BUDGET_LADDER.iter().enumerate() {
            let at = budget_position(*rung);
            assert!(
                (at - i as f32).abs() < 1e-4,
                "{rung} MB is rung {i} and sits at {at}",
            );
            assert_eq!(ladder_index(at, prefs::UNDO_BUDGET_LADDER.len()), i);
        }
        // Half way between 2048 and 4096 in the value is *past* half way along
        // the rail, because the rungs are doublings: 3072 is 0.585 of the way.
        let between = budget_position(3072);
        assert!(
            between > 5.5 && between < 6.0,
            "a budget between two rungs landed at {between}",
        );
    }

    /// Every string a shape tree paints, with where it painted it, and every
    /// toggle-sized rectangle. A `Shape::Vec` is what a widget's own painting
    /// comes back as, so this recurses rather than reading the top level.
    fn drawn(shape: &egui::Shape, texts: &mut Vec<(String, Rect)>, toggles: &mut Vec<Rect>) {
        match shape {
            egui::Shape::Text(text) => texts.push((
                text.galley.text().to_owned(),
                Rect::from_min_size(text.pos, text.galley.size()),
            )),
            // `widgets::toggle` is the one control drawn as a 28×16 rounded
            // fill; nothing else on the pane has that shape.
            egui::Shape::Rect(r) if (r.rect.size() - vec2(28.0, 16.0)).length() < 0.01 => {
                toggles.push(r.rect)
            }
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    drawn(shape, texts, toggles);
                }
            }
            _ => {}
        }
    }

    /// The two brush-size-drag preferences are on the General pane and a press
    /// on each one's toggle flips the flag the gesture reads.
    ///
    /// A guard on the model is not a guard on the panel: `BrushResize` is
    /// tested in `editor`, and nothing there can see whether the pane offers
    /// the switch at all or wires it to the right field. So this presses the
    /// toggle egui actually drew — found by its row's label — and reads the
    /// flag off the editor afterwards.
    #[test]
    fn the_brush_resize_toggles_flip_the_flags_the_gesture_reads() {
        let _serial = prefs::prefs_lock();
        let ctx = egui::Context::default();
        crate::theme::install_fonts(&ctx);
        let palette = Palette::of(ThemeKind::Graphite);
        crate::theme::apply(&ctx, &palette);
        // Tall enough that nothing on the pane is below the fold: the pane is
        // drawn bare, without `pane`'s scroll area, so every row is reachable.
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(WIDTH - RAIL_WIDTH, 3000.0));
        let mut ed = Editor::default();
        let mut now = 0.0f64;
        let mut run = |ed: &mut Editor, events: Vec<egui::Event>| {
            now += 0.05;
            let out = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(screen),
                    time: Some(now),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let mut actions = crate::ui::UiActions::default();
                    general_pane(ui, &palette, ed, &mut actions);
                },
            );
            let mut texts = Vec::new();
            let mut toggles = Vec::new();
            for clipped in &out.shapes {
                drawn(&clipped.shape, &mut texts, &mut toggles);
            }
            (texts, toggles)
        };
        // Three passes build the font atlas, so the rows are where they will
        // settle before anything is aimed at them.
        for _ in 0..3 {
            run(&mut ed, vec![]);
        }

        for (label, read) in [
            (
                "Resize only while pressed",
                (|ed: &Editor| ed.ui.resize_needs_press) as fn(&Editor) -> bool,
            ),
            ("Start at the circle's edge", |ed: &Editor| {
                ed.ui.resize_from_edge
            }),
        ] {
            let (texts, toggles) = run(&mut ed, vec![]);
            let (_, row) = texts
                .iter()
                .find(|(t, _)| t == label)
                .unwrap_or_else(|| panic!("the General pane draws no row called {label:?}"));
            // The toggle on that row is the one whose vertical centre is the
            // label's: `controls::row` puts the control at the right end of
            // the label's own line.
            let toggle = toggles
                .iter()
                .find(|r| (r.center().y - row.center().y).abs() < row.height())
                .copied()
                .unwrap_or_else(|| panic!("no toggle on the {label:?} row"));
            assert!(!read(&ed), "{label} starts off");
            let at = toggle.center();
            let button = |pressed: bool| egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed,
                modifiers: egui::Modifiers::default(),
            };
            run(&mut ed, vec![egui::Event::PointerMoved(at)]);
            run(&mut ed, vec![button(true)]);
            run(&mut ed, vec![button(false)]);
            assert!(
                read(&ed),
                "pressing the toggle on the {label:?} row did not switch it on"
            );
        }
    }

    /// Drawing the pane does not change the budget, and a figure between two
    /// rungs is one of the cases that has to hold.
    ///
    /// A rail over a ladder is exactly the shape that snaps a value on the frame
    /// it is first drawn, and the figure it would snap to is not the one the
    /// preferences file holds. It writes a **process-global** if it regresses,
    /// hence the lock — see `prefs::prefs_lock`.
    #[test]
    fn drawing_the_undo_row_leaves_the_budget_alone() {
        let _serial = prefs::prefs_lock();
        let ctx = egui::Context::default();
        let palette = Palette::of(ThemeKind::Graphite);
        for megabytes in [prefs::MIN_UNDO_BUDGET_MB, 512, 3072, 32768] {
            let mut ed = Editor::default();
            ed.history.set_budget(prefs::undo_budget_bytes(megabytes));
            for _ in 0..3 {
                let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                    undo_section(ui, &palette, &mut ed);
                });
            }
            assert_eq!(
                ed.history.budget_bytes(),
                prefs::undo_budget_bytes(megabytes),
                "drawing the row moved a budget of {megabytes} MB",
            );
        }
    }

    /// The budget field fits the line it is drawn into.
    ///
    /// It is drawn through `ui.new_child(max_rect(header))`, which allocates
    /// nothing in the parent — so a field taller than its slot paints over its
    /// neighbours instead of pushing them down, and no layout test can see it.
    /// `inset_field` is a bordered well with its own margin, where
    /// `widgets::number_field` is a bare `TextEdit` with `Margin::ZERO`, so it
    /// is genuinely the taller of the two and this is the first caller to give
    /// one a fixed height.
    ///
    /// Measured rather than eyeballed, because nobody here can look at the pane
    /// in a test. Three passes: a fresh context lays text out against a
    /// half-built font atlas and the size it reports is not the one it settles
    /// at.
    #[test]
    fn the_budget_field_fits_the_line_it_is_drawn_into() {
        let ctx = egui::Context::default();
        let palette = Palette::of(ThemeKind::Graphite);
        let mut measured = 0.0f32;
        for _ in 0..3 {
            let _ = ctx.run_ui(egui::RawInput::default(), |ui| {
                // The widest thing anybody types into it, which is also the
                // tallest: one line of the monospace face plus the well.
                let mut buffer = budget_bare(prefs::MAX_UNDO_BUDGET_MB);
                let _ = inset_field(
                    ui,
                    &palette,
                    egui::Id::new("budget-field-measure"),
                    &mut buffer,
                    BUDGET_FIELD,
                    FontId::monospace(text::TINY),
                );
                measured = ui.min_rect().height();
            });
        }
        assert!(
            measured <= BUDGET_LINE,
            "the budget field is {measured} points tall in a {BUDGET_LINE}-point line",
        );
    }

    /// A budget somebody typed lands, and Escape on the same buffer abandons it.
    ///
    /// **This is the half `committed_budget`'s own doc comment concedes is not a
    /// pure function**, and leaving it untested is the recorded failure: a critic
    /// reverted one call site elsewhere in this project and 1,485 tests stayed
    /// green. Deleting `budget_field`'s `key_pressed(Escape)` guard passes every
    /// other test in this file.
    ///
    /// The buffer is seeded rather than typed, because what has to be exercised
    /// is the commit path — the frame the caret has left — and egui has already
    /// dropped the focus by then, so a real keystroke would add machinery
    /// without adding reach.
    #[test]
    fn a_typed_budget_lands_and_escape_abandons_it() {
        let _serial = prefs::prefs_lock();
        let palette = Palette::of(ThemeKind::Graphite);

        let typed = |input: egui::RawInput| {
            let ctx = egui::Context::default();
            let mut ed = Editor::default();
            ed.history.set_budget(prefs::undo_budget_bytes(512));
            ctx.data_mut(|d| d.insert_temp(budget_buffer_id(), "2048".to_owned()));
            let _ = ctx.run_ui(input, |ui| undo_section(ui, &palette, &mut ed));
            (
                (ed.history.budget_bytes() / (1024 * 1024)) as u32,
                ctx.data(|d| d.get_temp::<String>(budget_buffer_id())),
            )
        };

        let (landed, left) = typed(egui::RawInput::default());
        assert_eq!(landed, 2048, "a typed budget did not reach the history");
        assert!(left.is_none(), "the buffer outlived the commit");

        let escaped = egui::RawInput {
            events: vec![egui::Event::Key {
                key: egui::Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::default(),
            }],
            ..Default::default()
        };
        let (after, left) = typed(escaped);
        assert_eq!(
            after, 512,
            "Escape applied the buffer instead of dropping it"
        );
        assert!(left.is_none(), "Escape left the buffer to be applied later");
    }

    /// A pane that is not in front forgets what was half typed in it, and the
    /// one in front keeps it.
    ///
    /// Both halves are the assertion: a rule that forgot everything every frame
    /// would pass the first and make the field impossible to type in.
    ///
    /// It measures [`forget_absent_panes`] rather than [`show`], and that is a
    /// stated limit rather than an oversight — `show` reads and may write the
    /// preferences file of whoever runs the suite, which no test here may do.
    /// What this buys is that the rule is enumerated over the tabs in one place
    /// instead of an `if` per pane, so the next field cannot be the one nobody
    /// wrote a gate for.
    #[test]
    fn a_pane_that_is_not_in_front_forgets_what_was_half_typed_in_it() {
        let ctx = egui::Context::default();
        for showing in [
            None,
            Some(SettingsTab::General),
            Some(SettingsTab::InputAndPen),
            Some(SettingsTab::Themes),
            Some(SettingsTab::Shortcuts),
        ] {
            ctx.data_mut(|d| d.insert_temp(budget_buffer_id(), "2048".to_owned()));
            forget_absent_panes(&ctx, showing);
            let kept = ctx
                .data(|d| d.get_temp::<String>(budget_buffer_id()))
                .is_some();
            assert_eq!(
                kept,
                showing == Some(SettingsTab::General),
                "a half-typed budget was handled wrongly while showing {showing:?}",
            );
        }
    }

    /// The pane draws whatever library it was seeded with, and reads the disk
    /// only when it was seeded with none.
    ///
    /// This is the whole of how `docshot` keeps a contributor's own themes out
    /// of a committed README picture, and how the two measurements above stop
    /// depending on the machine running them. It is checked here rather than
    /// left to the preview, because the preview wants a GPU and this does not.
    #[test]
    fn a_seeded_library_is_what_the_pane_reads() {
        let ctx = egui::Context::default();
        let dir = std::env::temp_dir().join(format!("umber-themes-seed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut library = ThemeLibrary::load_from(&dir);
        library
            .duplicate(
                "Seeded",
                ThemeKind::Graphite,
                Palette::of(ThemeKind::Graphite),
            )
            .expect("a fresh directory");
        stage_themes(&ctx, library);

        let mut ed = Editor::default();
        let state = load_themes(&ctx, &mut ed);
        let names: Vec<&str> = state
            .library()
            .expect("seeded")
            .themes()
            .iter()
            .map(|t| t.name.as_str())
            .collect();
        assert_eq!(names, ["Seeded"], "the pane read a library nobody seeded");

        // And an empty one is empty, which is what `docshot` seeds: whatever
        // the machine's own directory holds must not reach the picture.
        stage_themes(&ctx, ThemeLibrary::default());
        let mut ed = Editor::default();
        let state = load_themes(&ctx, &mut ed);
        assert!(
            state.library().expect("seeded").themes().is_empty(),
            "an empty seed still let the user's directory through"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What the footer costs must fit the room the pane keeps for it.
    ///
    /// This is the assertion that actually pins the fix, and the one below is
    /// not: `pane` now allocates exactly the height it was handed and draws the
    /// footer into a `new_child`, which never advances the parent — so the
    /// pane's own height can no longer fail whatever the footer turns out to
    /// cost. What *would* fail instead is silent: the footer paints outside its
    /// rectangle, and nothing clips it. So the footer is measured on its own,
    /// in a rectangle of its own, against the reserve.
    #[test]
    fn the_footer_fits_the_room_the_pane_keeps_for_it() {
        let ctx = egui::Context::default();
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(WIDTH, HEIGHT))),
            ..Default::default()
        };
        let palette = Palette::of(ThemeKind::Graphite);
        let mut ed = Editor::default();
        let mut measured = 0.0;
        for _ in 0..3 {
            let _ = ctx.run_ui(input.clone(), |ui| {
                // The width the *pane* hands it, which is the column less the
                // pane's own margin. Measured in the bare column the footer had
                // 56 points it does not have, and the path label is
                // `.truncate()`d rather than wrapped — so the day that label
                // wraps instead, a test taking the wider figure would stay
                // green while the footer overflowed.
                let inner = WIDTH - RAIL_WIDTH - PANE_MARGIN as f32 * 2.0;
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(Rect::from_min_size(pos2(0.0, 0.0), vec2(inner, HEIGHT)))
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                storage_footer(&mut child, &palette, &mut ed);
                measured = child.min_rect().height();
            });
        }
        assert!(
            measured <= FOOTER_RESERVE,
            "the footer draws {measured} points into a {FOOTER_RESERVE}-point reserve, \
             so it paints outside the rectangle the pane gives it",
        );
    }

    /// And every pane is the *height* it was given, which is what makes the
    /// rail beside it reach the bottom of the dialog.
    ///
    /// The rail is exactly the dialog's height by construction. The modal is as
    /// tall as the taller of the two, so a pane that overran left the rail —
    /// with the version and the licence at its foot — stopping short of the
    /// bottom edge. It overran by thirteen points, which is `FOOTER_RESERVE`
    /// having been estimated at 34 while the footer cost 47.
    #[test]
    fn the_rail_reaches_the_bottom_of_every_settings_pane() {
        let rail = measure(None).y;
        assert_eq!(rail, HEIGHT, "the rail is not the dialog's height");
        for tab in [
            SettingsTab::General,
            SettingsTab::InputAndPen,
            SettingsTab::Themes,
            SettingsTab::Shortcuts,
            SettingsTab::Performance,
        ] {
            let height = measure(Some(tab)).y;
            assert!(
                height <= rail,
                "the {tab:?} pane is {height} points tall beside a {rail}-point rail, \
                 so the modal grows and the rail stops short",
            );
        }
    }

    /// A theme in a directory of the test's own, in hand, with the editor's
    /// fields filled from it.
    fn staged(tag: &str) -> (std::path::PathBuf, Editor, Themes) {
        let dir = std::env::temp_dir().join(format!("umber-themes-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut library = ThemeLibrary::load_from(&dir);
        let id = library
            .duplicate(
                "Mine",
                ThemeKind::Graphite,
                Palette::of(ThemeKind::Graphite),
            )
            .expect("a fresh directory");
        let mut state = Themes {
            store: Ok(std::sync::Arc::new(library)),
            filled_from: String::new(),
            hex: Vec::new(),
            name: String::new(),
            confirming: None,
            picking: None,
        };
        let mut ed = Editor::default();
        ed.custom_theme = state.library().and_then(|l| l.get(&id).cloned());
        state.refill(&ed);
        (dir, ed, state)
    }

    /// The whole of what "make a theme, edit it, and have it survive a restart"
    /// comes down to, without a window: a colour typed into the editor reaches
    /// the palette the interface is drawn in **and** the file on disk, in the
    /// same gesture.
    ///
    /// There is no Save button, so this is the only thing standing between the
    /// page and the state it was in before — a theme editor that saved nothing.
    #[test]
    fn a_colour_typed_into_the_editor_reaches_the_file_it_came_from() {
        let (dir, mut ed, mut state) = staged("typed");
        let id = ed.custom_theme.as_ref().expect("in hand").id.clone();
        let at = Token::ALL
            .iter()
            .position(|t| *t == Token::Accent)
            .expect("the accent is a token");

        state.hex[at] = "#123456".to_owned();
        set_token(&mut ed, &mut state, Token::Accent, at);

        let wanted = Color32::from_rgb(0x12, 0x34, 0x56);
        assert_eq!(ed.palette().accent, wanted, "the interface did not follow");
        assert_eq!(state.hex[at], "#123456", "the field was not normalised");
        // Reopened from the directory, which is exactly what the next launch
        // does.
        let reopened = ThemeLibrary::load_from(&dir);
        assert_eq!(
            reopened.get(&id).expect("still there").palette.accent,
            wanted,
            "the edit did not reach the file, so a restart would lose it"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Opening the picker on a colour and closing it again moves nothing.
    ///
    /// The two conversions are the only thing between a palette and the wheel,
    /// and a level lost in the pair would mean every token drifted each time
    /// somebody opened its chip to *look* — and drifted onto the disk, because
    /// [`token_picker`] reads the round trip as a change and writes on the next
    /// release. Silently, over months.
    ///
    /// **Swept over the whole domain, not over the shipped themes.** A theme is
    /// somebody's own file and a token is any hex they can type, so a test over
    /// `Palette::of` would be a test of the twenty-odd colours this project
    /// happens to ship — a fixture wearing the costume of coverage. The shipped
    /// palettes are checked as well, because those are the ones a fresh install
    /// meets first.
    #[test]
    fn opening_the_picker_on_a_colour_and_closing_it_moves_nothing() {
        // Every channel byte against a coarse grid of the other two, and both
        // ends of every axis: the sextant boundaries are where the hue
        // arithmetic is least well conditioned.
        for r in 0..=255u8 {
            for g in [0u8, 1, 63, 127, 128, 200, 254, 255] {
                for b in [0u8, 1, 63, 127, 128, 200, 254, 255] {
                    let colour = Color32::from_rgb(r, g, b);
                    assert_eq!(
                        colour_of(hsv_of(colour)),
                        colour,
                        "a round trip moved #{r:02X}{g:02X}{b:02X}"
                    );
                }
            }
        }
        for kind in ThemeKind::ALL {
            let palette = Palette::of(kind);
            for token in Token::ALL {
                let colour = palette.token(token);
                assert_eq!(
                    colour_of(hsv_of(colour)),
                    colour,
                    "{} moved {}",
                    kind.label(),
                    token.label()
                );
            }
        }
    }

    /// Holding a colour reaches the palette and writes no file; saving writes
    /// it.
    ///
    /// **This is half of the rule and it says which half.** It drives the two
    /// functions and therefore cannot see *when* `token_picker` calls the
    /// second one — delete the throttle there and this stays green while the
    /// file is written every frame of a hue drag.
    /// `the_theme_file_is_written_when_the_gesture_ends_and_not_during_it` is
    /// the other half, over `should_write_theme`, which is a pure function for
    /// exactly that reason.
    ///
    /// What this half is for: live to the palette is what lets a colour be
    /// judged against the thing it is for, which is the whole reason the picker
    /// is here rather than in a preview box; and `hold_token` writing no file
    /// is what makes a throttle possible at all.
    #[test]
    fn a_colour_held_on_the_wheel_reaches_the_palette_before_the_file() {
        let (dir, mut ed, mut state) = staged("held");
        let id = ed.custom_theme.as_ref().expect("in hand").id.clone();
        let at = Token::ALL
            .iter()
            .position(|t| *t == Token::Accent)
            .expect("the accent is a token");
        let was = ed.palette().accent;
        let wanted = Color32::from_rgb(0x12, 0x34, 0x56);

        assert!(
            hold_token(&mut ed, &mut state, Token::Accent, at, wanted),
            "a new colour has to report that the palette moved"
        );
        assert_eq!(ed.palette().accent, wanted, "the interface did not follow");
        assert_eq!(state.hex[at], "#123456", "the readout did not follow");
        assert_eq!(
            ThemeLibrary::load_from(&dir)
                .get(&id)
                .expect("still there")
                .palette
                .accent,
            was,
            "the file was written mid-drag"
        );

        // Holding the same colour again is not a change, so a picker that has
        // not moved asks for no write at all.
        assert!(
            !hold_token(&mut ed, &mut state, Token::Accent, at, wanted),
            "an unchanged colour reported a change"
        );

        save_theme_in_hand(&mut ed, &mut state);
        assert_eq!(
            ThemeLibrary::load_from(&dir)
                .get(&id)
                .expect("still there")
                .palette
                .accent,
            wanted,
            "letting go did not write the colour"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// When the theme file is written, as a rule rather than as four lines
    /// buried in a drawing function.
    ///
    /// `a_colour_held_on_the_wheel_reaches_the_palette_before_the_file` below
    /// drives `hold_token` and `save_theme_in_hand` and therefore says nothing
    /// about *when* the second one is called — delete the throttle from
    /// `token_picker` and it stays green while the file is written on every
    /// frame of a hue drag. This is the half that was only reasoning.
    #[test]
    fn the_theme_file_is_written_when_the_gesture_ends_and_not_during_it() {
        // Nothing to write is nothing to write, whatever the pointer is doing.
        for closing in [false, true] {
            for gesturing in [false, true] {
                assert!(!should_write_theme(false, closing, gesturing));
            }
        }
        // Mid-drag: the palette has the colour and the disk waits.
        assert!(!should_write_theme(true, false, true));
        // The hand comes off.
        assert!(should_write_theme(true, false, false));
        // And Escape with a button still held — press on the hue ring, drag,
        // hit Escape without letting go. This is the one case `closing` exists
        // for, and without it the picker would be gone with the colour applied
        // to the palette and never written.
        assert!(should_write_theme(true, true, true));
    }

    /// **Escape over a half-typed hex leaves the theme alone.**
    ///
    /// The recorded defect, and it needed a window to see: egui's default
    /// `EventFilter` has `escape: false`, so the caret is dropped by
    /// `Focus::begin_pass` *before* the row is drawn and the field reports an
    /// ordinary blur — which used to apply the buffer, so Escape over `#C08`
    /// painted `#CC0088` into the theme and wrote it to disk. Nothing on the
    /// field distinguishes that blur from a click elsewhere; the key itself is
    /// the only evidence, and it is still in the input while the row draws
    /// because `egui::Modal` consumes it after its content.
    ///
    /// Driven through the real [`token_row`] rather than through `set_token`,
    /// because `set_token` is not where the mistake was — a guard on it would
    /// have passed against the defect the whole time.
    #[test]
    fn escape_over_a_half_typed_hex_leaves_the_theme_alone() {
        use egui::{Event, Key, Modifiers, RawInput, Rect};

        let ctx = egui::Context::default();
        let (dir, mut ed, mut state) = staged("escape");
        let palette = Palette::of(ThemeKind::Graphite);
        let at = Token::ALL
            .iter()
            .position(|t| *t == Token::Window)
            .expect("a token");
        let before = ed.palette().token(Token::Window);
        let field = egui::Id::new(("theme-token-field", Token::Window.id()));

        // **Inside a real `egui::Modal`**, because the argument the fix rests
        // on is about one: the row may read Escape only because `Modal`
        // consumes it in `should_close`, which runs *after* its content. Drawn
        // bare, this test would pass against a framework that took the key
        // first and would say nothing about the claim in the comment it
        // guards. `should_close` is called for the same reason — that is where
        // the consumption happens.
        let frame = |ed: &mut Editor, state: &mut Themes, events: Vec<Event>| {
            let _ = ctx.run_ui(
                RawInput {
                    screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(WIDTH, HEIGHT))),
                    events,
                    ..Default::default()
                },
                |ui| {
                    let modal = egui::Modal::new(egui::Id::new("settings"))
                        .show_fitted(ui.ctx(), |ui| {
                            token_row(ui, &palette, ed, state, Token::Window, true)
                        });
                    let _ = modal.should_close();
                },
            );
        };

        // Drawn once so the field exists for egui, then handed the caret.
        frame(&mut ed, &mut state, Vec::new());
        ctx.memory_mut(|m| m.request_focus(field));
        frame(&mut ed, &mut state, Vec::new());
        assert_eq!(
            ctx.memory(|m| m.focused()),
            Some(field),
            "the field never took the caret, so this test proves nothing"
        );

        // Half a colour — three digits is a legal short hex, which is exactly
        // what made the old behaviour damaging rather than merely untidy — and
        // then Escape.
        state.hex[at] = "#C08".to_owned();
        frame(
            &mut ed,
            &mut state,
            vec![Event::Key {
                key: Key::Escape,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            }],
        );

        assert_eq!(
            ed.palette().token(Token::Window),
            before,
            "Escape applied a half-typed hex"
        );
        assert_eq!(
            state.hex[at],
            themelib::hex(before),
            "the readout was left disagreeing with the chip beside it"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// New theme copies what is in front of you, puts it in hand, and writes
    /// it — and Delete takes it and its file away and falls back to the
    /// built-in it was made from.
    ///
    /// The two ends of the path the design drew and the code did not have: the
    /// card used to be dashed and dead with a tooltip saying so.
    #[test]
    fn new_theme_makes_one_that_is_in_hand_and_on_disk_and_delete_takes_it_back() {
        let dir = std::env::temp_dir().join(format!("umber-themes-new-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut state = Themes {
            store: Ok(std::sync::Arc::new(ThemeLibrary::load_from(&dir))),
            filled_from: String::new(),
            hex: Vec::new(),
            name: String::new(),
            confirming: None,
            picking: None,
        };
        let mut ed = Editor::default();
        ed.ui.theme = ThemeKind::Paper;
        assert!(ed.custom_theme.is_none());

        new_theme(&mut state, &mut ed);
        let made = ed.custom_theme.clone().expect("New theme put one in hand");
        assert_eq!(made.base, ThemeKind::Paper, "it copied what was in front");
        assert_eq!(ed.palette(), Palette::of(ThemeKind::Paper));
        assert_ne!(made.name, "Paper", "and did not take the built-in's name");
        assert_eq!(
            ThemeLibrary::load_from(&dir)
                .get(&made.id)
                .map(|t| t.name.clone()),
            Some(made.name.clone()),
            "a theme that is only in memory is one a closed window loses"
        );
        assert_eq!(state.hex.len(), Token::ALL.len(), "the fields were filled");

        delete_theme(&mut state, &mut ed);
        assert!(ed.custom_theme.is_none());
        assert_eq!(
            ed.ui.theme,
            ThemeKind::Paper,
            "it must fall back to the built-in it was made from"
        );
        assert!(ThemeLibrary::load_from(&dir).themes().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A hex that will not read leaves the palette exactly as it was, and the
    /// field keeps what was typed so it can be corrected. A theme that quietly
    /// took black for a misread line would be a theme with an invisible
    /// interface in it.
    #[test]
    fn a_colour_that_will_not_read_changes_nothing() {
        let (dir, mut ed, mut state) = staged("bad");
        let before = ed.palette();
        let at = Token::ALL
            .iter()
            .position(|t| *t == Token::Window)
            .expect("a token");

        for bad in ["", "#12345", "rebeccapurple"] {
            state.hex[at] = bad.to_owned();
            assert!(
                !set_token(&mut ed, &mut state, Token::Window, at),
                "{bad} was read as a colour"
            );
            assert_eq!(ed.palette(), before, "{bad} moved the palette");
            // While the field has the caret this is right: it is what somebody
            // is typing. What puts the readout back is the *caller*, on the
            // blur — see `token_row`, and the test below.
            assert_eq!(state.hex[at], bad, "{bad} was taken out of the field");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Nothing the pane was part way through may outlive the page it was
    /// started on.
    ///
    /// Escape looks like it should abandon a field and does not: egui's
    /// `TextEdit` handles no `Key::Escape` and `egui::Modal` takes it to close
    /// the dialog, so the field is simply never drawn again and `lost_focus` is
    /// never seen. Left alone, reopening the page showed a name the theme did
    /// not have — whose next blur would apply the rename somebody thought they
    /// had cancelled — and a hex readout the chip beside it disagreed with.
    #[test]
    fn walking_away_from_the_page_forgets_what_was_half_typed() {
        let ctx = egui::Context::default();
        let (dir, ed, mut state) = staged("forget");
        let at = Token::ALL
            .iter()
            .position(|t| *t == Token::Window)
            .expect("a token");

        state.hex[at] = "rebeccapurple".to_owned();
        state.name = "half a name".to_owned();
        state.confirming = ed.custom_theme.as_ref().map(|t| t.id.clone());
        state.picking = Some(Picking {
            token: Token::Window,
            hsv: umber_core::Hsv::new(200.0, 0.5, 0.5),
            unsaved: false,
        });
        store_themes(&ctx, state);

        forget_themes_edit(&ctx);

        let mut back = ctx
            .data(|d| d.get_temp::<Themes>(themes_id()))
            .expect("the state is still there");
        assert!(back.confirming.is_none(), "a Delete stayed armed");
        assert!(
            back.picking.is_none(),
            "a colour picker stayed open, so it would reappear over a token \
             somebody chose on another page"
        );
        assert!(
            back.library().is_some(),
            "the library was thrown away with the edit, so the next visit \
             re-reads the directory"
        );
        // And the way back in fills the fields from the theme, not from what
        // was abandoned.
        back.refill(&ed);
        assert_eq!(back.name, ed.custom_theme.as_ref().unwrap().name);
        assert_eq!(
            back.hex[at],
            themelib::hex(ed.palette().token(Token::Window))
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The Themes page, in front of a built-in and in front of a theme somebody
    /// made.
    ///
    /// Written rather than asserted, for the reason `layers_panel_preview` is:
    /// the two things that went wrong here were a *layout* — a box wider than
    /// the pane, and two buttons drawn with no gap between them — and no
    /// assertion about widgets catches "these look like one control".
    /// `docshot::Stage` is the only thing in the crate that can look at a piece
    /// of interface.
    ///
    /// ```sh
    /// cargo test -p umber-app themes_pane_preview -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "writes preview PNGs and wants a GPU; run deliberately"]
    #[cfg(debug_assertions)]
    fn themes_pane_preview() {
        use crate::docshot;

        let Some(mut stage) = docshot::Stage::new() else {
            eprintln!("no GPU adapter: nothing to draw into. Skipped.");
            return;
        };
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/themes-pane");
        std::fs::create_dir_all(&dir).expect("create the preview directory");

        // A library of this test's own, so the picture does not depend on —
        // and cannot write into — whatever themes the machine running it has.
        let staged = dir.join("library");
        let _ = std::fs::remove_dir_all(&staged);
        let mut library = ThemeLibrary::load_from(&staged);
        let mut palette = Palette::of(ThemeKind::Graphite);
        palette.set_token(Token::Accent, egui::Color32::from_rgb(0x6E, 0x9E, 0xC8));
        let made = library
            .duplicate("Midnight oil", ThemeKind::Graphite, palette)
            .expect("a fresh directory");

        for (name, mine) in [
            ("1-built-in", None),
            (
                "2-custom",
                ThemeLibrary::load_from(&staged).get(&made).cloned(),
            ),
        ] {
            let mut ed = Editor::default();
            ed.layout = crate::dock::Layout::default();
            ed.ui.settings_open = true;
            ed.ui.settings_tab = SettingsTab::Themes;
            ed.custom_theme = mine;
            stage_themes(&stage.ctx, ThemeLibrary::load_from(&staged));
            let palette = ed.palette();
            let field = vec2(1048.0, 688.0);
            let image = stage.shoot(field, 1.5, &palette, palette.backdrop, |ui| {
                show(ui, &palette, &mut ed, &mut crate::ui::UiActions::default())
            });
            let written = docshot::write_png(&dir.join(format!("{name}.png")), &image)
                .expect("write the preview");
            println!("{}", written.0.display());
        }
    }
}
