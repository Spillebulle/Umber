//! Send to cutter: the form [`Editor::cutter`] holds, drawn as a modal.
//!
//! The shape is [`crate::tracedlg`]'s. The dialog *asks*
//! (`Editor::cutter_request`) and `App` does the work, because a job has to
//! settle a stroke, a float and a Path tool draft before the paths are read,
//! and only `App` can do that. What the form does own is the [`Worker`] once
//! one is running, and [`CutterForm::pump`] is how its events become the
//! stage line, the log and the outcome, so all of that is testable here with
//! a scripted machine and no window.
//!
//! **Nobody here has a Silhouette.** The log is what the artist who does will
//! copy and send back, which is why it records every transfer and why it has a
//! Copy log button above it rather than at the end of two thousand lines.
//!
//! Every rule about what a job *is* is `umber_core::cutjob`'s, and every rule
//! about the conversation is `crate::cutter`'s. This file is the drawing.

use egui::Ui;
use umber_core::PathRole;
use umber_core::cutjob::{self, Job, JobRefusal, JobSettings, Page};
use umber_core::document::Document;
use umber_core::layer::LayerStack;
use umber_core::machine::Machine;

use crate::controls;
use crate::cutter::{self, Device, Event, Opener, Stage, Timing, Work, Worker};
use crate::editor::Editor;
use crate::tabs;
use crate::tabs::FitModal as _;
use crate::theme::{Palette, text};
use crate::widgets;

/// The width of one of the dialog's two columns.
///
/// Two columns because one was taller than a 1080p window: the machine and
/// the job's settings on the left, the alignment, the summary and the log on
/// the right. `the_dialog_fits_a_small_window` holds the height.
const COLUMN: f32 = 340.0;
/// The air between the columns.
const COLUMN_GAP: f32 = 24.0;
/// The dialog's width.
const WIDTH: f32 = COLUMN * 2.0 + COLUMN_GAP;
/// The log's height, fixed so a growing log scrolls rather than growing the
/// dialog.
const LOG_HEIGHT: f32 = 120.0;
/// The most lines the log keeps. Past it, lines are let go from the middle.
pub const MAX_LOG_LINES: usize = 2000;
/// The lines at the start of the log that are never let go: the version,
/// the firmware, the setup and the marks search, which are what a report
/// from the machine needs most and what a long job's polling used to push
/// out first.
pub const LOG_HEAD_LINES: usize = 200;

/// Whether this platform has a link at all.
const SUPPORTED: bool = cfg!(windows);

const FIRST_TEST: &str = "For a first test, put a pen in the holder and use plain paper.";
pub(crate) const WINDOWS_ONLY: &str = "Sending to a cutter works on Windows only for now.";
const NO_MARKS: &str = "This document has no registration marks. Switch them on in the File menu.";
const MARKS_DO_NOT_FIT: &str = "This page cannot hold registration marks.";
const STOPPING: &str = "Stopping. The cutter is finishing the part it was already sent.";
const BLADE_DEPTH: &str = "For the AutoBlade. Off leaves the blade as it was last set.";
const MAT: &str = "On when the sheet is stuck to the cutting mat. Off when it is fed in bare.";
pub(crate) const NO_MACHINE: &str = "No cutter that Umber can drive is connected.";
const NO_CUTTER: &str = "No cutter found. Plug it in with USB and switch it on.";
const UNTRIED: &str =
    "Nobody has reported a cut on this model yet. Start with a pen on plain paper.";
const NO_MAT_COMMAND: &str = "This model is not told about a mat.";
const NO_SENSOR: &str = "This model does not read registration marks.";
const ALIGN: &str = "If a cut lands beside the print, move it here. A cut that landed 1 mm too far \
                     right wants Move right at -1.0.";
const LEAN: &str = "If the cut is right at the top of the sheet and drifts further off lower down, \
                    use Lean right. Measure how far off it is 100 mm below the top marks. 1 mm too \
                    far right there wants -1.0.";
/// How far the lean rail reaches either way, in millimetres per 100 mm.
const LEAN_REACH: f32 = 5.0;
/// How often the dialog looks for machines while it is up and idle, in
/// seconds.
const SCAN_EVERY: f64 = 1.0;
/// How far the alignment rails reach either way, in millimetres.
const ALIGN_REACH: f32 = 10.0;
const HUNG: &str =
    "If this does not finish, copy the log, switch the cutter off, then close Umber.";
/// How long a check may run before [`HUNG`] is said. A check is three
/// harmless commands and a few seconds at the most.
const CHECK_PATIENCE: f64 = 10.0;
/// How long a stop may run before [`HUNG`] is said. A stop waits for the
/// machine to finish up to a kilobyte of moves, which can be a while.
const STOP_PATIENCE: f64 = 60.0;
/// The depth the rail starts at the first time it is switched on.
const FIRST_DEPTH: u8 = 3;

/// What the dialog has asked `App` to do, spent once after the frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutterRequest {
    Check,
    Send,
    Stop,
}

/// What the form is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutterPhase {
    Idle,
    Checking,
    Sending(Stage),
    /// A stop was asked for and the worker has not answered yet.
    Stopping,
}

/// What the summary line was worked out from. Anything that changes the plan
/// is in here, so a frame where none of it moved reuses the line.
#[derive(Clone, Copy, Debug, PartialEq)]
struct SummaryKey {
    revision: u64,
    /// Which vector layers are shown, folded to one number. An eye does not
    /// move `vector_revision`, and a hidden layer's paths are not sent.
    shown: u64,
    settings: JobSettings,
    size: glam::UVec2,
    dpi_bits: u32,
    marks: bool,
    /// The machine the plan was made for, by its ids.
    machine: (u16, u16),
}

struct Summary {
    key: SummaryKey,
    line: String,
    refused: bool,
}

/// The Send to cutter form. Above the `--- documents ---` line on
/// [`Editor`]: it describes the machine on the desk, not a document, and a
/// job that is running belongs to no tab.
///
/// **One set of settings per role, for the session.** A blade and a pen want
/// different pressures, so switching role shows that role's own settings, as
/// the artist last left them, rather than resetting either.
pub struct CutterForm {
    pub open: bool,
    /// Cut or Plot. Never Ink: the dialog does not offer it.
    pub role: PathRole,
    pub cut: JobSettings,
    pub plot: JobSettings,
    pub phase: CutterPhase,
    pub log: Vec<String>,
    /// `log` joined, kept beside it so the read-only text field and Copy log
    /// do not join two thousand lines every frame.
    log_text: String,
    /// How the last piece of work ended: the line to show, or why it failed.
    pub outcome: Option<Result<String, String>>,
    /// The work in flight. Only one at a time.
    pub worker: Option<Worker>,
    /// The log's last line is this status exchange, seen this many times in
    /// a row.
    repeated: Option<(String, usize)>,
    /// Lines let go from the middle of the log so far.
    left_out: usize,
    summary: Option<Summary>,
    /// How many times the summary has been planned, which is what a test
    /// reads to say it is not planned every frame.
    planned: usize,
    /// The blade depth last on the rail, so switching the depth off and on
    /// again brings back the figure rather than resetting it.
    last_depth: u8,
    /// When, on egui's clock, the phase in front began, for a phase with no
    /// button in it.
    waiting_since: Option<(CutterPhase, f64)>,
    /// Every Silhouette plugged in, as of the last look.
    pub devices: Vec<Device>,
    /// The path of the machine the artist picked, where more than one is
    /// plugged in. One that has been unplugged since is passed over by
    /// [`cutter::pick`], not forgotten, so it is picked again when it returns.
    pub chosen: Option<String>,
    /// When, on egui's clock, the machines were last looked for.
    scanned_at: Option<f64>,
    /// How the machines are looked for. `None` looks for nothing, which is
    /// what a test wants: a test must not depend on what is plugged into the
    /// machine it runs on.
    pub scan: Option<fn() -> Vec<Device>>,
    /// How far every cut is moved, right and down, in tenths of a millimetre.
    /// One figure for both roles, because it describes the machine's sensor
    /// and not the tool. Kept in the preferences.
    pub nudge: (i16, i16),
    /// How far a cut is moved right for every 100 mm down the sheet, in
    /// tenths of a millimetre. Kept in the preferences beside the nudge.
    pub lean: i16,
}

impl Default for CutterForm {
    fn default() -> Self {
        Self {
            open: false,
            role: PathRole::Cut,
            cut: JobSettings::new(PathRole::Cut),
            plot: JobSettings::new(PathRole::Plot),
            phase: CutterPhase::Idle,
            log: Vec::new(),
            log_text: String::new(),
            outcome: None,
            worker: None,
            repeated: None,
            left_out: 0,
            summary: None,
            planned: 0,
            last_depth: FIRST_DEPTH,
            waiting_since: None,
            devices: Vec::new(),
            chosen: None,
            scanned_at: None,
            scan: if cfg!(test) {
                None
            } else {
                Some(cutter::UsbPrint::detect)
            },
            nudge: (0, 0),
            lean: 0,
        }
    }
}

/// The label a role is offered under, or `None` for one the dialog does not
/// offer. Exhaustive, so a fourth role has to be answered here.
fn offered(role: PathRole) -> Option<&'static str> {
    match role {
        PathRole::Cut => Some("Cut"),
        PathRole::Plot => Some("Plot"),
        PathRole::Ink => None,
    }
}

impl CutterForm {
    /// The settings of the role in front.
    pub fn settings(&self) -> JobSettings {
        match self.role {
            PathRole::Cut | PathRole::Ink => self.cut,
            PathRole::Plot => self.plot,
        }
    }

    fn settings_mut(&mut self) -> &mut JobSettings {
        match self.role {
            PathRole::Cut | PathRole::Ink => &mut self.cut,
            PathRole::Plot => &mut self.plot,
        }
    }

    /// The machine a job would go to: the one picked, or the first plugged
    /// in that Umber drives. `None` where there is none.
    pub fn machine(&self) -> Option<&'static Machine> {
        cutter::pick(&self.devices, self.chosen.as_deref()).and_then(Device::machine)
    }

    /// The machine the summary is planned for. With none plugged in that is
    /// the widest there is, so the line still counts the paths and never
    /// refuses a page for a machine nobody has; Send is off without a real
    /// one, so nothing planned this way is ever sent.
    fn planning_machine(&self) -> &'static Machine {
        self.machine().unwrap_or_else(widest_machine)
    }

    /// The settings a job is planned with: marks only where this page can
    /// hold them and the machine can read them, which is what the switch
    /// shows when it is disabled.
    fn effective(&self, page: &Page) -> JobSettings {
        let s = self.settings();
        JobSettings {
            role: self.role,
            use_marks: s.use_marks && page.marks.is_some() && self.planning_machine().marks,
            nudge: self.nudge,
            lean: self.lean,
            ..s
        }
    }

    /// The job the dialog would send, planned exactly as `App` plans the one
    /// it does send.
    pub fn plan_job(&self, layers: &LayerStack, doc: &Document) -> Result<Job, JobRefusal> {
        let page = Page::of(doc);
        let settings = self.effective(&page);
        cutjob::plan(
            &cutjob::paths_of(layers, settings.role),
            &settings,
            &page,
            self.planning_machine(),
        )
    }

    /// Look for machines again where the last look is old enough, and say
    /// how long until the next one is due. Never while work is in flight: the
    /// machine is held by the job then and the list cannot change what it
    /// does.
    fn rescan(&mut self, now: f64) -> Option<f64> {
        let scan = self.scan?;
        if self.busy() {
            return None;
        }
        let due = self.scanned_at.is_none_or(|at| now - at >= SCAN_EVERY);
        if due {
            let found = scan();
            if found != self.devices {
                self.devices = found;
            }
            self.scanned_at = Some(now);
        }
        Some(SCAN_EVERY)
    }

    /// Whether work is in flight. The dialog cannot be closed while it is.
    pub fn busy(&self) -> bool {
        let working = match self.phase {
            CutterPhase::Idle => false,
            CutterPhase::Checking | CutterPhase::Sending(_) | CutterPhase::Stopping => true,
        };
        working || self.worker.is_some()
    }

    /// Why Umber may not be closed right now, where a job is in flight.
    ///
    /// The machine holds up to a kilobyte of moves and goes on cutting them
    /// whatever happens to Umber, so closing mid-job leaves the blade moving
    /// with nothing sending the end block that lifts it, and nothing on
    /// screen to stop it. The close is refused instead, and the sentence says
    /// what to do: Stop is in the dialog, which cannot be closed while busy.
    pub fn close_refusal(&self) -> Option<tabs::Notice> {
        self.busy().then(|| tabs::Notice {
            title: "The cutter is still working".to_string(),
            lines: vec![
                "Umber stays open until the cutter has finished. Closing now would leave \
                 the machine moving with nothing to stop it."
                    .to_string(),
                "To end the job early, press Stop in the cutter dialog and wait for the \
                 machine to finish the part it was already sent."
                    .to_string(),
            ],
        })
    }

    /// The summary line and whether it is a refusal, planned again only when
    /// something it depends on has changed.
    fn summary(&mut self, layers: &LayerStack, doc: &Document) -> (&str, bool) {
        let key = SummaryKey {
            revision: layers.vector_revision(),
            shown: shown_vector_layers(layers),
            settings: self.effective(&Page::of(doc)),
            size: doc.size,
            dpi_bits: doc.dpi.to_bits(),
            marks: doc.marks,
            machine: {
                let m = self.planning_machine();
                (m.vendor, m.product)
            },
        };
        if self.summary.as_ref().is_none_or(|s| s.key != key) {
            self.planned += 1;
            let (line, refused) = match self.plan_job(layers, doc) {
                Ok(job) => (summary_line(&job, self.role), false),
                Err(why) => (why.sentence(), true),
            };
            self.summary = Some(Summary { key, line, refused });
        }
        let s = self.summary.as_ref().expect("planned above");
        (&s.line, s.refused)
    }

    /// Start a piece of work, unless one is already running.
    pub fn begin(
        &mut self,
        work: Work,
        open: Opener,
        timing: Timing,
        wake: impl Fn() + Send + 'static,
    ) {
        if self.busy() {
            return;
        }
        if self.log.is_empty() {
            self.push_line(format!("Umber {}", env!("CARGO_PKG_VERSION")));
        }
        self.phase = match &work {
            Work::Check => {
                self.push_line("Check connection".to_string());
                CutterPhase::Checking
            }
            Work::Send(job) => {
                self.push_line(send_header(job));
                CutterPhase::Sending(Stage::Connecting)
            }
        };
        self.trim_log();
        self.outcome = None;
        self.worker = Some(Worker::start(work, open, timing, wake));
    }

    /// Ask a running job to stop. A check is three harmless commands and is
    /// left to finish.
    pub fn stop(&mut self) {
        match self.phase {
            CutterPhase::Sending(_) => {
                if let Some(worker) = &self.worker {
                    worker.stop();
                    self.phase = CutterPhase::Stopping;
                }
            }
            CutterPhase::Idle | CutterPhase::Checking | CutterPhase::Stopping => {}
        }
    }

    /// Collect what the worker has said since the last frame.
    pub fn pump(&mut self) {
        let Some(worker) = self.worker.as_mut() else {
            return;
        };
        let events = worker.poll();
        self.absorb(events);
    }

    /// Fold events into the form: lines into the log, a stage into the phase,
    /// and the final event into the outcome, after which the worker is gone.
    pub fn absorb(&mut self, events: Vec<Event>) {
        for event in events {
            match event {
                Event::Line(line) => self.push_line(line),
                Event::Stage(stage) => match self.phase {
                    // A stop is said until the worker answers it.
                    CutterPhase::Stopping | CutterPhase::Checking => {}
                    CutterPhase::Idle | CutterPhase::Sending(_) => {
                        self.phase = match stage {
                            // The worker saw the stop itself: there is
                            // nothing left to press.
                            Stage::Stopping => CutterPhase::Stopping,
                            Stage::Connecting
                            | Stage::FindingMarks
                            | Stage::Cutting { .. }
                            | Stage::Finishing => CutterPhase::Sending(stage),
                        };
                    }
                },
                Event::Checked(outcome) | Event::Sent(outcome) => {
                    self.push_line(match &outcome {
                        Ok(line) | Err(line) => line.clone(),
                    });
                    self.outcome = Some(outcome);
                    self.phase = CutterPhase::Idle;
                    self.worker = None;
                }
            }
        }
        self.trim_log();
    }

    /// Add a line, folding a status query and its answer into one line, and
    /// a run of identical exchanges into that line with a count.
    fn push_line(&mut self, line: String) {
        let answers_a_query = line.starts_with("< ")
            && self.log.last().map(String::as_str) == Some(crate::cutter::STATUS_LOG_LINE);
        if !answers_a_query {
            // A query waits for its answer with `repeated` left as it was,
            // because the line before it is what the exchange may repeat.
            if line != crate::cutter::STATUS_LOG_LINE {
                self.repeated = None;
            }
            self.append(line);
            return;
        }
        self.pop_line();
        let exchange = format!("{}  {line}", crate::cutter::STATUS_LOG_LINE);
        match self.repeated.take() {
            Some((last, seen)) if last == exchange => {
                let seen = seen + 1;
                self.pop_line();
                self.append(format!("{exchange}  (x {seen})"));
                self.repeated = Some((exchange, seen));
            }
            Some(_) | None => {
                self.append(exchange.clone());
                self.repeated = Some((exchange, 1));
            }
        }
    }

    fn append(&mut self, line: String) {
        self.log_text.push_str(&line);
        self.log_text.push('\n');
        self.log.push(line);
    }

    fn pop_line(&mut self) {
        if let Some(line) = self.log.pop() {
            self.log_text.truncate(self.log_text.len() - line.len() - 1);
        }
    }

    /// Past [`MAX_LOG_LINES`], let lines go from the middle, once per batch:
    /// the first [`LOG_HEAD_LINES`] stay, then one line saying how many were
    /// left out, then the newest.
    fn trim_log(&mut self) {
        if self.log.len() <= MAX_LOG_LINES {
            return;
        }
        let excess = self.log.len() - MAX_LOG_LINES;
        if self.left_out == 0 {
            // Room for the marker as well.
            let gone = excess + 1;
            self.log.drain(LOG_HEAD_LINES..LOG_HEAD_LINES + gone);
            self.left_out = gone;
            self.log
                .insert(LOG_HEAD_LINES, left_out_line(self.left_out));
        } else {
            let from = LOG_HEAD_LINES + 1;
            self.log.drain(from..from + excess);
            self.left_out += excess;
            self.log[LOG_HEAD_LINES] = left_out_line(self.left_out);
        }
        self.log_text.clear();
        for line in &self.log {
            self.log_text.push_str(line);
            self.log_text.push('\n');
        }
    }

    /// Whether a phase with no button in it has gone on long enough to say
    /// how to get out of it, and if not, how many seconds until it has. A
    /// check and a stop are the two: there is nothing to press but to wait,
    /// and a driver that hangs would leave the dialog open for good.
    fn hung(&mut self, now: f64) -> (bool, Option<f64>) {
        let patience = match self.phase {
            CutterPhase::Checking => CHECK_PATIENCE,
            CutterPhase::Stopping => STOP_PATIENCE,
            CutterPhase::Idle | CutterPhase::Sending(_) => {
                self.waiting_since = None;
                return (false, None);
            }
        };
        let since = match self.waiting_since {
            Some((phase, at)) if phase == self.phase => at,
            _ => {
                self.waiting_since = Some((self.phase, now));
                now
            }
        };
        let waited = now - since;
        if waited >= patience {
            (true, None)
        } else {
            (false, Some(patience - waited))
        }
    }

    /// The whole log as text, one line each.
    pub fn log_text(&self) -> &str {
        &self.log_text
    }

    /// The dialog is being put up. The summary is planned afresh, whatever
    /// was cached when it was last closed, and an outcome from an earlier job
    /// is not shown against what may be another document. The log stays: it
    /// is what a report is copied from.
    pub fn opened(&mut self) {
        self.open = true;
        self.summary = None;
        if !self.busy() {
            self.outcome = None;
        }
    }
}

/// Which vector layers are shown, as one number: an FNV-1a fold over each
/// one's place in the stack and whether it is effectively visible, so a
/// folder's eye counts as well as the layer's own. No allocation, because it
/// is worked out every frame the dialog is up.
fn shown_vector_layers(layers: &LayerStack) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |v: u64| {
        for b in v.to_le_bytes() {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for (i, layer) in layers.layers().iter().enumerate() {
        if layer.vector().is_some() {
            mix(i as u64);
            mix(u64::from(layers.effective_visible(i)));
        }
    }
    h
}

/// The machine that reaches furthest across, which is what a summary is
/// planned for while none is plugged in.
fn widest_machine() -> &'static Machine {
    Machine::ALL
        .iter()
        .max_by(|a, b| a.width_mm.total_cmp(&b.width_mm))
        .unwrap_or(&Machine::PORTRAIT_3)
}

/// What the card says under a machine's name: how far across it cuts and
/// the mat it will be told about for this page.
fn machine_line(machine: &Machine, job_mat: Option<umber_core::machine::Mat>) -> String {
    let across = format!("Cuts up to {:.0} mm across.", machine.width_mm);
    match job_mat {
        Some(mat) => format!("{across} Mat: {}.", mat.label()),
        None => across,
    }
}

fn left_out_line(n: usize) -> String {
    format!("... {n} lines left out ...")
}

/// The log's first line for a job: every setting it was sent with, as the
/// job holds them, so a report says what the machine was actually told.
fn send_header(job: &Job) -> String {
    let s = job.settings();
    let depth = match s.blade_depth() {
        Some(d) => format!("blade depth {d}"),
        None => "blade depth not set".to_string(),
    };
    let mat = match job.mat() {
        Some(mat) => mat.label().to_string(),
        None => "off".to_string(),
    };
    format!(
        "Send to {}: {}, pressure {}, speed {}, passes {}, {depth}, registration marks {}, \
         cutting mat {mat}, moved {:.1} mm right and {:.1} mm down, leaning {:.1} mm right per \
         100 mm, {} {}, {:.1} mm",
        job.machine().name,
        offered(s.role).unwrap_or("Cut"),
        s.pressure,
        s.speed,
        s.passes,
        if s.use_marks { "on" } else { "off" },
        f32::from(s.nudge.0) * 0.1,
        f32::from(s.nudge.1) * 0.1,
        f32::from(s.lean) * 0.1,
        job.path_count(),
        if job.path_count() == 1 {
            "path"
        } else {
            "paths"
        },
        job.length_mm()
    )
}

/// "3 paths, 412 mm of cutting".
fn summary_line(job: &Job, role: PathRole) -> String {
    let n = job.path_count();
    let paths = if n == 1 { "path" } else { "paths" };
    let doing = match role {
        PathRole::Cut | PathRole::Ink => "cutting",
        PathRole::Plot => "drawing",
    };
    format!("{n} {paths}, {:.0} mm of {doing}", job.length_mm())
}

/// The line naming what a running job is doing. `role` is the job's: the
/// form is disabled while one runs, so the role in front cannot change.
fn stage_line(phase: CutterPhase, role: PathRole) -> Option<String> {
    match phase {
        CutterPhase::Idle => None,
        CutterPhase::Checking | CutterPhase::Sending(Stage::Connecting) => {
            Some("Looking for the cutter".to_string())
        }
        CutterPhase::Sending(Stage::FindingMarks) => {
            Some("Finding the registration marks".to_string())
        }
        CutterPhase::Sending(Stage::Cutting { block, of }) => {
            let doing = match role {
                PathRole::Cut | PathRole::Ink => "Cutting",
                PathRole::Plot => "Drawing",
            };
            Some(format!("{doing}, block {} of {of}", block + 1))
        }
        CutterPhase::Sending(Stage::Finishing) => Some("Finishing".to_string()),
        CutterPhase::Sending(Stage::Stopping) | CutterPhase::Stopping => Some(STOPPING.to_string()),
    }
}

/// Two rails on one line, each half the width, to keep the dialog short.
///
/// The figures can be typed, so the exactness a shorter rail gives up is still
/// there to be had.
fn side_by_side(ui: &mut Ui, add: impl FnOnce(&mut Ui, &mut Ui)) {
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 16.0;
        ui.columns(2, |columns| {
            let (a, b) = columns.split_at_mut(1);
            add(&mut a[0], &mut b[0]);
        });
    });
}

/// A rail for a whole number between `lo` and `hi`.
fn whole_row(ui: &mut Ui, p: &Palette, label: &str, value: &mut u8, lo: u8, hi: u8) {
    let span = f32::from(lo)..=f32::from(hi);
    let mut v = f32::from(*value);
    widgets::typed_row(
        ui,
        p,
        &mut v,
        &widgets::Rail {
            label,
            span: span.clone(),
            limit: span,
            log: false,
            snap: 1.0,
            deferred: false,
            figure: widgets::Figure::new(1.0, "", 0),
        },
    );
    *value = v.round().clamp(f32::from(lo), f32::from(hi)) as u8;
}

/// A rail for one alignment figure, kept in tenths of a millimetre.
fn align_row(ui: &mut Ui, p: &Palette, label: &str, reach: f32, tenths: &mut i16) {
    let span = -reach..=reach;
    let mut v = f32::from(*tenths) * 0.1;
    widgets::typed_row(
        ui,
        p,
        &mut v,
        &widgets::Rail {
            label,
            span: span.clone(),
            limit: span,
            log: false,
            snap: 0.1,
            deferred: false,
            figure: widgets::Figure::new(1.0, " mm", 1),
        },
    );
    *tenths = (v * 10.0).round().clamp(-reach * 10.0, reach * 10.0) as i16;
}

/// The card at the head of the dialog: which machine a job would go to.
///
/// Drawn from the list the last look found, so it is right as soon as the
/// dialog opens and follows a machine being plugged in or switched off with
/// no button to press.
fn machine_card(
    ui: &mut Ui,
    p: &Palette,
    form: &mut CutterForm,
    job_mat: Option<umber_core::machine::Mat>,
) {
    egui::Frame::NONE
        .fill(p.control)
        .stroke(egui::Stroke::new(1.0, p.border))
        .corner_radius(crate::theme::metrics::RADIUS)
        .inner_margin(egui::Margin::symmetric(12, 10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            let picked = cutter::pick(&form.devices, form.chosen.as_deref()).cloned();
            let Some(device) = picked else {
                // Nothing Umber drives. A Silhouette it does not is named,
                // so the artist knows the cable is fine.
                match form.devices.first() {
                    Some(unknown) => {
                        line(ui, p, &unknown.name());
                        ui.add_space(4.0);
                        caption(
                            ui,
                            p,
                            "Umber does not know this model yet, so nothing is sent to it.",
                        );
                    }
                    None => line(ui, p, NO_CUTTER),
                }
                return;
            };
            let drivable: Vec<&Device> = form
                .devices
                .iter()
                .filter(|d| d.machine().is_some())
                .collect();
            if drivable.len() > 1 {
                // Two of one model are told apart by their place in the list.
                let label = |d: &Device| {
                    let twins = drivable.iter().filter(|o| o.found == d.found).count();
                    if twins > 1 {
                        let nth = drivable
                            .iter()
                            .filter(|o| o.found == d.found)
                            .position(|o| o.path == d.path)
                            .unwrap_or(0);
                        format!("{} ({})", d.name(), nth + 1)
                    } else {
                        d.name()
                    }
                };
                let mut choose = None;
                widgets::dropdown(
                    ui,
                    p,
                    widgets::Dropdown::new(&label(&device))
                        .width(widgets::DropdownWidth::Fill)
                        .outlined(p.control),
                    |ui| {
                        for d in &drivable {
                            if ui
                                .selectable_label(d.path == device.path, label(d))
                                .clicked()
                            {
                                choose = Some(d.path.clone());
                            }
                        }
                    },
                );
                if choose.is_some() {
                    form.chosen = choose;
                }
            } else {
                heading(ui, p, &device.name());
            }
            if let Some(machine) = device.machine() {
                ui.add_space(4.0);
                caption(ui, p, &machine_line(machine, job_mat));
                if !machine.tried {
                    ui.add_space(4.0);
                    caption(ui, p, UNTRIED);
                }
            }
        });
}

/// Draw the Send to cutter dialog, if it is open.
pub fn show(root: &mut Ui, p: &Palette, ed: &mut Editor) {
    if !ed.cutter.open {
        return;
    }
    if offered(ed.cutter.role).is_none() {
        ed.cutter.role = PathRole::Cut;
    }
    let nudge_before = (ed.cutter.nudge, ed.cutter.lean);
    let page = Page::of(&ed.doc);
    let marks_fit = page.marks.is_some();
    let doc_marks = ed.doc.marks;
    let busy = ed.cutter.busy();
    let phase = ed.cutter.phase;
    let (hung, due) = ed.cutter.hung(root.ctx().input(|i| i.time));
    if let Some(seconds) = due {
        // One frame when the line is due, so it appears without the pointer
        // moving, and none in between.
        root.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64(seconds));
    }
    // One look a second while the dialog is up and idle, and one frame to
    // take it. That is not perpetual repainting: it ends with the dialog.
    if let Some(seconds) = ed.cutter.rescan(root.ctx().input(|i| i.time)) {
        root.ctx()
            .request_repaint_after(std::time::Duration::from_secs_f64(seconds));
    }
    let machine = ed.cutter.machine();
    let limits = ed.cutter.planning_machine();
    // The mat the job would declare, for the card. Asked of the machine
    // directly so the card can say it while the job itself is refused.
    let card_mat = if ed.cutter.settings().mat {
        machine.and_then(|m| m.mat_for((page.size_mm.x, page.size_mm.y)))
    } else {
        None
    };
    let layers = &ed.layers;
    let doc = &ed.doc;
    let form = &mut ed.cutter;
    let mut close = false;
    let mut request = None;
    // Whether the summary is a refusal, which is what Send is drawn from.
    let mut refused = true;

    let modal = egui::Modal::new(egui::Id::new("send-to-cutter"))
        .frame(tabs::dialog_frame(p))
        .show_fitted(root.ctx(), |ui| {
            ui.set_width(WIDTH);
            heading(ui, p, "Send to cutter");
            ui.add_space(12.0);
            ui.horizontal_top(|ui| {
                ui.vertical(|ui| {
                    ui.set_width(COLUMN);
                    // Nothing on the form changes a job that is running, so it is
                    // not offered as though it might.
                    ui.add_enabled_ui(!busy, |ui| {
                        machine_card(ui, p, form, card_mat);
                        ui.add_space(12.0);
                        caption(ui, p, "Role");
                        ui.add_space(6.0);
                        let roles: Vec<(PathRole, &str)> = PathRole::ALL
                            .into_iter()
                            .filter_map(|r| offered(r).map(|label| (r, label)))
                            .collect();
                        widgets::segmented(ui, p, &mut form.role, &roles);
                        ui.add_space(12.0);

                        if !limits.marks {
                            let mut off = false;
                            ui.add_enabled_ui(false, |ui| {
                                widgets::toggle_row(ui, p, "Use registration marks", &mut off);
                            });
                            ui.add_space(4.0);
                            caption(ui, p, NO_SENSOR);
                        } else if marks_fit {
                            widgets::toggle_row(
                                ui,
                                p,
                                "Use registration marks",
                                &mut form.settings_mut().use_marks,
                            );
                        } else {
                            // Shown off, and the artist's own choice is left as it was
                            // for the day the page can hold marks.
                            let mut off = false;
                            ui.add_enabled_ui(false, |ui| {
                                widgets::toggle_row(ui, p, "Use registration marks", &mut off);
                            });
                            ui.add_space(4.0);
                            caption(
                                ui,
                                p,
                                if doc_marks {
                                    MARKS_DO_NOT_FIT
                                } else {
                                    NO_MARKS
                                },
                            );
                        }
                        ui.add_space(8.0);
                        if limits.mats.is_empty() {
                            let mut off = false;
                            ui.add_enabled_ui(false, |ui| {
                                widgets::toggle_row(ui, p, "Cutting mat", &mut off);
                            });
                            ui.add_space(4.0);
                            caption(ui, p, NO_MAT_COMMAND);
                        } else {
                            widgets::toggle_row(ui, p, "Cutting mat", &mut form.settings_mut().mat);
                            ui.add_space(4.0);
                            caption(ui, p, MAT);
                        }
                        ui.add_space(12.0);

                        // The rails reach as far as this machine does, and a figure
                        // left over from a machine that reached further is brought
                        // in, so what the rail shows is what is sent.
                        let s = form.settings_mut();
                        s.pressure = s.pressure.clamp(1, limits.max_pressure);
                        s.speed = s.speed.clamp(1, limits.max_speed);
                        side_by_side(ui, |a, b| {
                            whole_row(a, p, "Pressure", &mut s.pressure, 1, limits.max_pressure);
                            whole_row(b, p, "Speed", &mut s.speed, 1, limits.max_speed);
                        });
                        ui.add_space(8.0);
                        whole_row(ui, p, "Passes", &mut s.passes, 1, 5);

                        // A pen has no blade, so the depth is offered for a cut alone,
                        // and only on a machine whose blade is set from here.
                        match form.role {
                            PathRole::Cut if !limits.autoblade => {}
                            PathRole::Cut => {
                                ui.add_space(12.0);
                                let mut on = form.cut.depth.is_some();
                                widgets::toggle_row(ui, p, "Set blade depth", &mut on);
                                form.cut.depth = match (on, form.cut.depth) {
                                    (true, Some(d)) => Some(d),
                                    (true, None) => Some(form.last_depth),
                                    (false, Some(d)) => {
                                        form.last_depth = d;
                                        None
                                    }
                                    (false, None) => None,
                                };
                                if let Some(d) = form.cut.depth.as_mut() {
                                    ui.add_space(8.0);
                                    whole_row(ui, p, "Blade depth", d, 0, 10);
                                }
                                ui.add_space(4.0);
                                caption(ui, p, BLADE_DEPTH);
                            }
                            PathRole::Plot | PathRole::Ink => {}
                        }
                    });
                });
                // The row puts its own spacing either side of this.
                ui.add_space(COLUMN_GAP - 2.0 * ui.spacing().item_spacing.x);
                ui.vertical(|ui| {
                    ui.set_width(COLUMN);
                    ui.add_enabled_ui(!busy, |ui| {
                        caption(ui, p, "Alignment");
                        ui.add_space(6.0);
                        side_by_side(ui, |a, b| {
                            align_row(a, p, "Move right", ALIGN_REACH, &mut form.nudge.0);
                            align_row(b, p, "Move down", ALIGN_REACH, &mut form.nudge.1);
                        });
                        ui.add_space(4.0);
                        caption(ui, p, ALIGN);
                        ui.add_space(8.0);
                        align_row(ui, p, "Lean right", LEAN_REACH, &mut form.lean);
                        ui.add_space(4.0);
                        caption(ui, p, LEAN);
                    });
                    ui.add_space(12.0);

                    // After the controls, so a role or a figure changed this frame is
                    // summarised this frame rather than on the next one.
                    let (summary, is_refusal) = form.summary(layers, doc);
                    refused = is_refusal;
                    line(ui, p, summary);
                    ui.add_space(6.0);
                    caption(ui, p, FIRST_TEST);
                    if !SUPPORTED {
                        ui.add_space(4.0);
                        caption(ui, p, WINDOWS_ONLY);
                    }
                    ui.add_space(12.0);

                    if let Some(stage) = stage_line(phase, form.role) {
                        line(ui, p, &stage);
                        if hung {
                            ui.add_space(4.0);
                            caption(ui, p, HUNG);
                        }
                    } else if let Some(outcome) = &form.outcome {
                        match outcome {
                            Ok(said) | Err(said) => line(ui, p, said),
                        }
                    }

                    if !form.log.is_empty() {
                        ui.add_space(12.0);
                        ui.horizontal(|ui| {
                            if tabs::button(ui, p, "Copy log", false) {
                                ui.ctx().copy_text(form.log_text().to_owned());
                            }
                        });
                        ui.add_space(6.0);
                        egui::ScrollArea::vertical()
                            .id_salt("cutter-log")
                            .max_height(LOG_HEIGHT)
                            .min_scrolled_height(LOG_HEIGHT)
                            .auto_shrink([false, false])
                            .stick_to_bottom(true)
                            .show(ui, |ui| {
                                // A `&str` is a read-only buffer, so this is a real,
                                // selectable text field that cannot be edited.
                                let mut text = form.log_text();
                                ui.add(
                                    egui::TextEdit::multiline(&mut text)
                                        .font(egui::FontId::monospace(text::TINY))
                                        .desired_width(f32::INFINITY)
                                        .text_color(p.text_muted),
                                );
                            });
                    }
                });
            });

            ui.add_space(16.0);
            // Inside a `horizontal`, for `canvasdlg`'s reason.
            ui.horizontal(|ui| match phase {
                CutterPhase::Idle => {
                    if tabs::button(ui, p, "Close", false) {
                        close = true;
                    }
                    controls::button_row(ui, |ui| {
                        let send = ui
                            .add_enabled_ui(SUPPORTED && machine.is_some() && !refused, |ui| {
                                tabs::button(ui, p, "Send", true)
                            })
                            .inner;
                        if send {
                            request = Some(CutterRequest::Send);
                        }
                        let check = ui
                            .add_enabled_ui(SUPPORTED && machine.is_some(), |ui| {
                                tabs::button(ui, p, "Check connection", false)
                            })
                            .inner;
                        if check {
                            request = Some(CutterRequest::Check);
                        }
                    });
                }
                CutterPhase::Sending(_) => {
                    controls::button_row(ui, |ui| {
                        if tabs::button(ui, p, "Stop", false) {
                            request = Some(CutterRequest::Stop);
                        }
                    });
                }
                // A check is three harmless commands and a stop is already
                // asked: there is nothing to press but to wait.
                CutterPhase::Checking | CutterPhase::Stopping => {}
            });
        });

    // Escape, a click outside and Close all close the dialog, but never under
    // a running job: the dialog is the only thing on screen that can stop it.
    if (close || modal.should_close()) && !busy {
        ed.cutter.open = false;
    }
    // The alignment is a preference. The file is written on the usual
    // schedule, not here.
    if (ed.cutter.nudge, ed.cutter.lean) != nudge_before {
        crate::prefs::mark_dirty();
    }
    if request.is_some() {
        ed.cutter_request = request;
    }
}

fn heading(ui: &mut Ui, p: &Palette, label: &str) {
    ui.label(
        egui::RichText::new(label)
            .size(text::CONTROL)
            .color(p.text_strong)
            .strong(),
    );
}

fn line(ui: &mut Ui, p: &Palette, label: &str) {
    ui.add(
        egui::Label::new(
            egui::RichText::new(label)
                .size(text::SMALL)
                .color(p.text_strong),
        )
        .wrap(),
    );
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
    use crate::cutter::{Link, LinkError};
    use crate::theme::ThemeKind;
    use egui::{Pos2, Rect, pos2, vec2};
    use glam::Vec2;
    use umber_core::{Node, Path, VectorObject};

    struct Shot {
        texts: Vec<(String, Rect)>,
        buttons: Vec<Rect>,
        toggles: Vec<Rect>,
        /// Every rectangle the height of `widgets::progress_bar`.
        bars: Vec<Rect>,
        copied: Vec<String>,
        /// How long egui was asked to wait before the next frame.
        repaint: std::time::Duration,
    }

    impl Shot {
        fn has(&self, label: &str) -> bool {
            self.texts.iter().any(|(t, _)| t == label)
        }

        fn at(&self, label: &str) -> Pos2 {
            self.texts
                .iter()
                .find(|(t, _)| t == label)
                .map(|(_, r)| r.center())
                .unwrap_or_else(|| panic!("nothing on screen reads {label:?}: {:?}", self.words()))
        }

        fn words(&self) -> Vec<&str> {
            self.texts.iter().map(|(t, _)| t.as_str()).collect()
        }
    }

    fn walk(shape: &egui::Shape, shot: &mut Shot) {
        match shape {
            egui::Shape::Text(t) => {
                let rect = t.galley.rect.translate(t.pos.to_vec2());
                shot.texts.push((t.galley.text().to_owned(), rect));
            }
            egui::Shape::Rect(r)
                if (r.rect.height() - tabs::BUTTON_HEIGHT).abs() < 0.5
                    && !shot.buttons.iter().any(|seen| {
                        seen.min.distance(r.rect.min) < 0.5 && seen.max.distance(r.rect.max) < 0.5
                    }) =>
            {
                shot.buttons.push(r.rect);
            }
            egui::Shape::Rect(r) if (r.rect.size() - vec2(28.0, 16.0)).length() < 0.5 => {
                shot.toggles.push(r.rect);
            }
            egui::Shape::Rect(r)
                if (r.rect.height() - crate::theme::metrics::PROGRESS_BAR).abs() < 0.25
                    && r.rect.width() > 40.0 =>
            {
                shot.bars.push(r.rect);
            }
            egui::Shape::Vec(inner) => {
                for shape in inner {
                    walk(shape, shot);
                }
            }
            _ => {}
        }
    }

    fn shot_of(output: &egui::FullOutput) -> Shot {
        let mut shot = Shot {
            texts: Vec::new(),
            buttons: Vec::new(),
            toggles: Vec::new(),
            bars: Vec::new(),
            copied: Vec::new(),
            repaint: output
                .viewport_output
                .get(&egui::ViewportId::ROOT)
                .map(|v| v.repaint_delay)
                .unwrap_or(std::time::Duration::MAX),
        };
        for clipped in &output.shapes {
            walk(&clipped.shape, &mut shot);
        }
        for command in &output.platform_output.commands {
            if let egui::OutputCommand::CopyText(t) = command {
                shot.copied.push(t.clone());
            }
        }
        shot
    }

    struct Harness {
        ctx: egui::Context,
        palette: Palette,
        now: f64,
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
                    screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 1000.0))),
                    time: Some(self.now),
                    events,
                    ..Default::default()
                },
                |ui| show(ui, &self.palette, ed),
            );
            shot_of(&output)
        }

        fn settled(&mut self, ed: &mut Editor) -> Shot {
            self.frame(ed, Vec::new());
            self.frame(ed, Vec::new())
        }

        /// Move, press and let go, a frame each. Answers the last frame.
        fn click(&mut self, ed: &mut Editor, at: Pos2) -> Shot {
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

        fn press(&mut self, ed: &mut Editor, label: &str) -> Shot {
            let shot = self.settled(ed);
            self.click(ed, shot.at(label))
        }
    }

    fn escape() -> egui::Event {
        egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::default(),
        }
    }

    fn square(role: PathRole, lo: f32, hi: f32) -> Path {
        Path {
            role,
            closed: true,
            nodes: [(lo, lo), (hi, lo), (hi, hi), (lo, hi)]
                .into_iter()
                .map(|(x, y)| Node::corner(Vec2::new(x, y)))
                .collect(),
            ink: None,
        }
    }

    const GUID: &str = "{28d78fad-5a12-11d1-ae5b-0000f803a8c2}";

    /// A Silhouette on USB with this product id.
    fn plugged(product: &str, serial: &str) -> Device {
        cutter::device_of(&format!(
            "\\\\?\\usb#vid_0b4d&pid_{product}#{serial}#{GUID}"
        ))
        .unwrap()
    }

    /// A form with a Portrait 3 plugged in, which is the machine every
    /// figure below was written against.
    fn form() -> CutterForm {
        CutterForm {
            devices: vec![plugged("113a", "a")],
            ..CutterForm::default()
        }
    }

    /// A4 at 300 dpi with marks, one cut and one plot square well inside
    /// them, and a Portrait 3 plugged in.
    fn opened() -> Editor {
        let mut ed = Editor::default();
        let mut doc = Document::new(2480, 3508).with_marks(true);
        doc.dpi = 300.0;
        ed.doc = doc;
        ed.layers
            .add_vector_layer(
                "paths",
                VectorObject::Paths(vec![
                    square(PathRole::Cut, 600.0, 1200.0),
                    square(PathRole::Plot, 700.0, 900.0),
                ]),
            )
            .unwrap();
        ed.open_cutter();
        ed.cutter.devices = vec![plugged("113a", "a")];
        ed
    }

    /// The dialog at its tallest: a machine with its untried caption, the
    /// blade depth on, an outcome and a log. One column of this was taller
    /// than a 1080p window, which is 720 points at 150% before the title bar
    /// and the menu come off, so the bound is well inside that.
    #[test]
    fn the_dialog_fits_a_small_window() {
        let mut h = Harness::new();
        let mut ed = opened();
        ed.cutter.cut.depth = Some(FIRST_DEPTH);
        ed.cutter.absorb(vec![
            Event::Line("> 2 \x1b\x04".to_string()),
            Event::Checked(Ok(
                "Connected. Firmware CAMEO V1.10. The cutter is ready.".to_string()
            )),
        ]);
        let shot = h.settled(&mut ed);
        assert!(shot.has("Blade depth") && shot.has("Copy log"));
        let rect = h
            .ctx
            .memory(|m| m.area_rect(egui::Id::new("send-to-cutter")))
            .expect("the dialog is up");
        // The harness window is 1000 tall, so this is the dialog's own
        // height and not one the fit has already cut down.
        assert!(
            rect.height() <= 640.0,
            "the dialog is {} tall",
            rect.height()
        );
        assert!(rect.width() <= 800.0, "the dialog is {} wide", rect.width());
    }

    /// Pictures of the dialog at its tallest, in a window it fits and in one
    /// it does not. No assertion says whether two columns read as one form.
    ///
    /// ```sh
    /// cargo test -p umber-app cutter_dialog_preview -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "writes preview PNGs and wants a GPU; run deliberately"]
    #[cfg(debug_assertions)]
    fn cutter_dialog_preview() {
        use crate::docshot;

        let Some(mut stage) = docshot::Stage::new() else {
            eprintln!("no GPU adapter: nothing to draw into. Skipped.");
            return;
        };
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/cutter-dialog");
        std::fs::create_dir_all(&dir).expect("create the preview directory");
        let palette = Palette::of(ThemeKind::Graphite);
        for (name, size) in [
            ("1-fits", vec2(1280.0, 680.0)),
            ("2-short-window", vec2(1000.0, 420.0)),
        ] {
            let mut ed = opened();
            ed.cutter.cut.depth = Some(FIRST_DEPTH);
            ed.cutter.absorb(vec![
                Event::Line("> 2 \x1b\x04".to_string()),
                Event::Line("< 16 CAMEO V1.10    \x03".to_string()),
                Event::Checked(Ok(
                    "Connected. Firmware CAMEO V1.10. The cutter is ready.".to_string()
                )),
            ]);
            let image = stage.shoot(size, 1.0, &palette, palette.backdrop, |root| {
                show(root, &palette, &mut ed);
            });
            let path = dir.join(format!("{name}.png"));
            let (path, ..) = docshot::write_png(&path, &image).expect("write the preview");
            eprintln!("{}", path.display());
        }
    }

    #[test]
    fn the_dialog_summarises_the_job_it_would_send() {
        let mut h = Harness::new();
        let mut ed = opened();
        let cut = ed.cutter.plan_job(&ed.layers, &ed.doc).unwrap();
        let shot = h.settled(&mut ed);
        let line = format!("1 path, {:.0} mm of cutting", cut.length_mm());
        assert!(shot.has(&line), "{line:?} not in {:?}", shot.words());
        for label in [
            "Send to cutter",
            "Cut",
            "Plot",
            "Use registration marks",
            "Pressure",
            "Speed",
            "Passes",
            FIRST_TEST,
            "Check connection",
            "Send",
            "Close",
        ] {
            assert!(shot.has(label), "{label:?}: {:?}", shot.words());
        }
        assert_eq!(shot.has(WINDOWS_ONLY), !SUPPORTED);
        // Planned once, however many frames it is drawn.
        assert_eq!(ed.cutter.planned, 1);

        // Plot is the other square and says drawing, with its own settings.
        let shot = h.press(&mut ed, "Plot");
        assert_eq!(ed.cutter.role, PathRole::Plot);
        let plot = ed.cutter.plan_job(&ed.layers, &ed.doc).unwrap();
        let line = format!("1 path, {:.0} mm of drawing", plot.length_mm());
        assert!(shot.has(&line), "{line:?} not in {:?}", shot.words());
        assert_ne!(cut.length_mm(), plot.length_mm());
        assert_eq!(ed.cutter.settings(), JobSettings::new(PathRole::Plot));

        // A changed setting on one role is kept for that role.
        ed.cutter.plot.pressure = 20;
        h.press(&mut ed, "Cut");
        assert_eq!(ed.cutter.settings(), JobSettings::new(PathRole::Cut));
        h.press(&mut ed, "Plot");
        assert_eq!(ed.cutter.settings().pressure, 20);

        // A new path is a new summary.
        let before = ed.cutter.planned;
        ed.layers
            .add_vector_layer(
                "more",
                VectorObject::Paths(vec![square(PathRole::Plot, 1300.0, 1400.0)]),
            )
            .unwrap();
        let shot = h.settled(&mut ed);
        assert!(
            shot.texts.iter().any(|(t, _)| t.starts_with("2 paths, ")),
            "{:?}",
            shot.words()
        );
        assert_eq!(ed.cutter.planned, before + 1);
    }

    #[test]
    fn the_blade_depth_is_offered_for_a_cut_alone() {
        let mut h = Harness::new();
        let mut ed = opened();
        let shot = h.settled(&mut ed);
        assert!(shot.has("Set blade depth"), "{:?}", shot.words());
        assert!(shot.has(BLADE_DEPTH));
        assert!(!shot.has("Blade depth"), "the rail is drawn while off");
        assert_eq!(ed.cutter.cut.depth, None);

        // The depth switch is the last pill on the form.
        let pill = shot.toggles.last().unwrap().center();
        let shot = h.click(&mut ed, pill);
        assert_eq!(ed.cutter.cut.depth, Some(FIRST_DEPTH));
        let shot = if shot.has("Blade depth") {
            shot
        } else {
            h.settled(&mut ed)
        };
        assert!(shot.has("Blade depth"), "{:?}", shot.words());
        // The job planned from the form carries it, and the summary was
        // planned again for it.
        let job = ed.cutter.plan_job(&ed.layers, &ed.doc).unwrap();
        assert!(job.setup_block().ends_with(b"TF3,1\x03"));

        // Off and on again brings back the figure that was on the rail.
        ed.cutter.cut.depth = Some(7);
        let shot = h.settled(&mut ed);
        h.click(&mut ed, shot.toggles.last().unwrap().center());
        assert_eq!(ed.cutter.cut.depth, None);
        let shot = h.settled(&mut ed);
        h.click(&mut ed, shot.toggles.last().unwrap().center());
        assert_eq!(ed.cutter.cut.depth, Some(7));

        // Plot draws none of it, and keeps none of it.
        let shot = h.press(&mut ed, "Plot");
        for gone in ["Set blade depth", "Blade depth", BLADE_DEPTH] {
            assert!(!shot.has(gone), "{gone} offered for a pen");
        }
        assert_eq!(ed.cutter.settings().depth, None);
    }

    #[test]
    fn the_cutting_mat_is_a_switch_of_its_own_for_each_role() {
        let mut h = Harness::new();
        let mut ed = opened();
        let shot = h.settled(&mut ed);
        assert!(shot.has("Cutting mat"), "{:?}", shot.words());
        assert!(shot.has(MAT), "{:?}", shot.words());
        assert!(ed.cutter.settings().mat);
        // Marks first, the mat second.
        assert!(shot.toggles.len() >= 2, "{:?}", shot.toggles);
        assert!(shot.at("Cutting mat").y > shot.at("Use registration marks").y);
        h.click(&mut ed, shot.toggles[1].center());
        assert!(!ed.cutter.settings().mat, "the mat switch did nothing");
        assert!(ed.cutter.settings().use_marks, "the wrong switch moved");
        let job = ed.cutter.plan_job(&ed.layers, &ed.doc).unwrap();
        assert!(job.setup_block().starts_with(b"TG0\x03"));

        // The pen's own setting was not touched.
        h.press(&mut ed, "Plot");
        assert!(ed.cutter.settings().mat);
        let job = ed.cutter.plan_job(&ed.layers, &ed.doc).unwrap();
        assert!(job.setup_block().starts_with(b"TG3\x03"));
    }

    #[test]
    fn the_log_header_says_the_cutting_mat() {
        let ed = opened();
        let mut form = form();
        let job = form.plan_job(&ed.layers, &ed.doc).unwrap();
        assert!(
            send_header(&job).contains(", cutting mat 8 by 12 inch, "),
            "{}",
            send_header(&job)
        );
        form.cut.mat = false;
        let job = form.plan_job(&ed.layers, &ed.doc).unwrap();
        assert!(
            send_header(&job).contains(", cutting mat off, "),
            "{}",
            send_header(&job)
        );
    }

    #[test]
    fn the_log_header_says_the_blade_depth() {
        let ed = opened();
        let mut form = form();
        let job = form.plan_job(&ed.layers, &ed.doc).unwrap();
        assert!(
            send_header(&job).contains(", blade depth not set, "),
            "{}",
            send_header(&job)
        );
        form.cut.depth = Some(4);
        let job = form.plan_job(&ed.layers, &ed.doc).unwrap();
        assert!(
            send_header(&job).contains(", blade depth 4, "),
            "{}",
            send_header(&job)
        );
        // A plot job is never sent one, so its header never claims one.
        form.role = PathRole::Plot;
        form.plot.depth = Some(4);
        let job = form.plan_job(&ed.layers, &ed.doc).unwrap();
        assert!(send_header(&job).contains(", blade depth not set, "));
    }

    #[test]
    fn the_log_header_counts_one_path_as_a_path() {
        let ed = opened();
        let form = form();
        let job = form.plan_job(&ed.layers, &ed.doc).unwrap();
        assert_eq!(job.path_count(), 1);
        assert!(
            send_header(&job).contains(", 1 path, "),
            "{}",
            send_header(&job)
        );
    }

    /// The eye is not part of the vector revision, so the summary has to be
    /// keyed on it separately, or a layer shown again goes on being refused.
    #[test]
    fn showing_a_hidden_layer_changes_the_summary() {
        let mut h = Harness::new();
        let mut ed = opened();
        let refusal = JobRefusal::NoPaths(PathRole::Cut).sentence();
        let index = (0..ed.layers.layers().len())
            .find(|&i| ed.layers.layers()[i].vector().is_some())
            .unwrap();

        ed.layers.get_mut(index).unwrap().visible = false;
        let shot = h.settled(&mut ed);
        assert!(shot.has(&refusal), "{:?}", shot.words());

        // Closed, shown again, opened again: the summary is the job's.
        h.press(&mut ed, "Close");
        assert!(!ed.cutter.open);
        ed.layers.get_mut(index).unwrap().visible = true;
        ed.open_cutter();
        let shot = h.settled(&mut ed);
        assert!(!shot.has(&refusal), "still refused: {:?}", shot.words());
        assert!(
            shot.texts.iter().any(|(t, _)| t.starts_with("1 path, ")),
            "{:?}",
            shot.words()
        );

        // And with the dialog left open the whole time.
        ed.layers.get_mut(index).unwrap().visible = false;
        assert!(h.settled(&mut ed).has(&refusal));
        ed.layers.get_mut(index).unwrap().visible = true;
        let shot = h.settled(&mut ed);
        assert!(!shot.has(&refusal), "still refused: {:?}", shot.words());
    }

    #[test]
    fn reopening_the_dialog_forgets_the_last_outcome() {
        let mut h = Harness::new();
        let mut ed = opened();
        ed.cutter.absorb(vec![Event::Sent(Ok("Sent.".to_string()))]);
        assert!(h.settled(&mut ed).has("Sent."));
        h.press(&mut ed, "Close");
        ed.open_cutter();
        let shot = h.settled(&mut ed);
        assert!(!shot.has("Sent."), "{:?}", shot.words());
        assert_eq!(ed.cutter.outcome, None);
        // The log is kept: it is what a report is copied from.
        assert!(!ed.cutter.log.is_empty());
    }

    #[test]
    fn a_refusal_is_shown_and_send_is_disabled() {
        let mut h = Harness::new();
        let mut ed = Editor::default();
        ed.open_cutter();
        let sentence = JobRefusal::NoPaths(PathRole::Cut).sentence();
        let shot = h.settled(&mut ed);
        assert!(shot.has(&sentence), "{:?}", shot.words());
        h.press(&mut ed, "Send");
        assert_eq!(ed.cutter_request, None, "a refused job could be sent");
        assert!(ed.cutter.worker.is_none());
    }

    #[test]
    fn marks_cannot_be_asked_for_on_a_document_without_them() {
        let mut h = Harness::new();
        let mut ed = opened();
        ed.doc.marks = false;
        assert!(ed.cutter.settings().use_marks, "the default asks for marks");
        let shot = h.settled(&mut ed);
        assert!(shot.has(NO_MARKS), "{:?}", shot.words());
        // Not the refusal a marked job would meet: the job is planned without.
        assert!(!shot.has(&JobRefusal::NoMarks.sentence()));
        assert!(
            shot.texts.iter().any(|(t, _)| t.starts_with("1 path, ")),
            "{:?}",
            shot.words()
        );
        // The pill is drawn and pressing it changes nothing. The marks are
        // the first pill; the mat's and the blade depth's are below it.
        assert_eq!(shot.toggles.len(), 3, "{:?}", shot.toggles);
        let pill = shot.toggles[0].center();
        h.click(&mut ed, pill);
        assert!(ed.cutter.settings().use_marks);
        assert!(
            !ed.cutter
                .plan_job(&ed.layers, &ed.doc)
                .unwrap()
                .settings()
                .use_marks
        );

        // With marks the pill is live and the caption gone.
        ed.doc.marks = true;
        let shot = h.settled(&mut ed);
        assert!(!shot.has(NO_MARKS), "{:?}", shot.words());
        h.click(&mut ed, shot.toggles[0].center());
        assert!(!ed.cutter.settings().use_marks, "a live switch did nothing");
    }

    #[test]
    fn umber_may_not_be_closed_while_a_job_is_in_flight() {
        let mut ed = opened();
        assert!(ed.cutter.close_refusal().is_none());
        for phase in [
            CutterPhase::Checking,
            CutterPhase::Sending(Stage::Cutting { block: 0, of: 3 }),
            CutterPhase::Stopping,
        ] {
            ed.cutter.phase = phase;
            let notice = ed.cutter.close_refusal().expect("a job refuses the close");
            assert!(notice.lines.iter().any(|l| l.contains("Stop")));
            assert!(!notice.lines.iter().any(|l| l.contains('\u{2014}')));
        }
        ed.cutter.phase = CutterPhase::Idle;
        assert!(ed.cutter.close_refusal().is_none());
    }

    #[test]
    fn while_sending_only_stop_is_offered_and_no_bar_is_drawn() {
        // The detector can see a bar where there is one.
        let ctx = egui::Context::default();
        let p = Palette::of(ThemeKind::Graphite);
        let output = ctx.run_ui(egui::RawInput::default(), |ui| {
            widgets::progress_bar(ui, &p, Some(0.5));
        });
        assert!(
            !shot_of(&output).bars.is_empty(),
            "the bar detector is blind"
        );

        let mut h = Harness::new();
        let mut ed = opened();
        ed.cutter.phase = CutterPhase::Sending(Stage::Cutting { block: 2, of: 12 });
        let shot = h.settled(&mut ed);
        assert!(shot.has("Cutting, block 3 of 12"), "{:?}", shot.words());
        // A pen draws, and the line says so.
        ed.cutter.role = PathRole::Plot;
        let drawing = h.settled(&mut ed);
        assert!(
            drawing.has("Drawing, block 3 of 12"),
            "{:?}",
            drawing.words()
        );
        assert!(!drawing.has("Cutting"), "{:?}", drawing.words());
        ed.cutter.role = PathRole::Cut;
        assert_eq!(shot.buttons.len(), 1, "{:?}", shot.words());
        assert!(shot.buttons[0].contains(shot.at("Stop")));
        for gone in ["Send", "Check connection", "Close"] {
            assert!(!shot.has(gone), "{gone} offered while sending");
        }
        assert!(shot.bars.is_empty(), "a bar was drawn: {:?}", shot.bars);

        h.press(&mut ed, "Stop");
        assert_eq!(ed.cutter_request, Some(CutterRequest::Stop));

        // Neither a check nor a stop already asked offers anything.
        for phase in [CutterPhase::Checking, CutterPhase::Stopping] {
            ed.cutter.phase = phase;
            let shot = h.settled(&mut ed);
            assert!(shot.buttons.is_empty(), "{phase:?}: {:?}", shot.words());
            assert!(shot.bars.is_empty());
        }
        assert!(h.settled(&mut ed).has(STOPPING));
        ed.cutter.phase = CutterPhase::Checking;
        assert!(h.settled(&mut ed).has("Looking for the cutter"));
    }

    /// A check or a stop has no button, so a driver that hangs would leave
    /// the artist with a dialog that cannot be closed. After a while it says
    /// what to do, and it says so without needing the pointer to move.
    #[test]
    fn a_wait_that_goes_on_too_long_says_how_to_get_out() {
        for (phase, after) in [(CutterPhase::Checking, 10.0), (CutterPhase::Stopping, 60.0)] {
            let mut h = Harness::new();
            let mut ed = opened();
            ed.cutter
                .absorb(vec![Event::Line("> 2 \\x1b\\x04".to_string())]);
            ed.cutter.phase = phase;
            // egui asks for a few frames of its own as the dialog appears;
            // what matters is what is asked for once those are over.
            let mut shot = h.settled(&mut ed);
            for _ in 0..10 {
                if !shot.repaint.is_zero() {
                    break;
                }
                shot = h.frame(&mut ed, Vec::new());
            }
            assert!(!shot.has(HUNG), "{phase:?}: said at once");
            // A frame is asked for at the moment the line is due, and not
            // every frame in between.
            let due = std::time::Duration::from_secs_f64(after);
            assert!(
                shot.repaint <= due && shot.repaint > due / 2,
                "{phase:?}: repaint in {:?}",
                shot.repaint
            );
            // The log can still be copied.
            assert!(shot.has("Copy log"), "{phase:?}: {:?}", shot.words());

            h.now += after - 2.0;
            assert!(!h.settled(&mut ed).has(HUNG), "{phase:?}: said too soon");
            h.now += 2.0;
            let shot = h.settled(&mut ed);
            assert!(shot.has(HUNG), "{phase:?}: {:?}", shot.words());
            assert!(shot.has("Copy log"));

            // Once it is over, the line goes, and a later wait counts from
            // its own beginning.
            ed.cutter.phase = CutterPhase::Idle;
            assert!(!h.settled(&mut ed).has(HUNG));
            ed.cutter.phase = phase;
            assert!(!h.settled(&mut ed).has(HUNG), "{phase:?}: the old clock");
        }
        // Cutting has a Stop button and is a long wait by nature: no line.
        let mut h = Harness::new();
        let mut ed = opened();
        ed.cutter.phase = CutterPhase::Sending(Stage::Cutting { block: 0, of: 3 });
        h.settled(&mut ed);
        h.now += 600.0;
        assert!(!h.settled(&mut ed).has(HUNG));
    }

    #[test]
    fn the_dialog_cannot_be_closed_while_a_job_runs() {
        let mut h = Harness::new();
        let mut ed = opened();
        ed.cutter.phase = CutterPhase::Sending(Stage::FindingMarks);
        h.settled(&mut ed);
        h.frame(&mut ed, vec![escape()]);
        assert!(ed.cutter.open, "Escape closed the dialog under a job");
        h.settled(&mut ed);
        h.click(&mut ed, pos2(5.0, 5.0));
        assert!(
            ed.cutter.open,
            "a click outside closed the dialog under a job"
        );

        // Once it is over, Escape closes it.
        ed.cutter.phase = CutterPhase::Idle;
        h.settled(&mut ed);
        h.frame(&mut ed, vec![escape()]);
        assert!(!ed.cutter.open);
        ed.open_cutter();
        h.press(&mut ed, "Close");
        assert!(!ed.cutter.open, "Close left the dialog open");
    }

    #[test]
    fn the_log_is_drawn_and_can_be_copied() {
        let mut h = Harness::new();
        let mut ed = opened();
        let shot = h.settled(&mut ed);
        assert!(
            !shot.has("Copy log"),
            "a log with nothing in it was offered"
        );
        ed.cutter.absorb(vec![
            Event::Line("> 2 \\x1b\\x04".to_string()),
            Event::Line("< 16 CAMEO V1.10    \\x03".to_string()),
            Event::Checked(Ok(
                "Connected. Firmware CAMEO V1.10. The cutter is ready.".to_string()
            )),
        ]);
        let shot = h.settled(&mut ed);
        assert!(
            shot.has("Connected. Firmware CAMEO V1.10. The cutter is ready."),
            "{:?}",
            shot.words()
        );
        let log = ed.cutter.log_text().to_owned();
        assert!(
            shot.texts
                .iter()
                .any(|(t, _)| t.contains("CAMEO V1.10    \\x03")),
            "the log text is not drawn: {:?}",
            shot.words()
        );
        let shot = h.press(&mut ed, "Copy log");
        assert_eq!(shot.copied, vec![log.clone()]);
        assert_eq!(
            log,
            "> 2 \\x1b\\x04\n< 16 CAMEO V1.10    \\x03\nConnected. Firmware CAMEO V1.10. \
             The cutter is ready.\n"
        );
    }

    /// A long job writes a status query and reads its answer four times a
    /// second; the log keeps one line for a run of identical ones.
    #[test]
    fn a_repeated_status_exchange_is_one_line_with_a_count() {
        let query = crate::cutter::STATUS_LOG_LINE;
        let exchange = |reply: &str| {
            vec![
                Event::Line(query.to_string()),
                Event::Line(reply.to_string()),
            ]
        };
        let mut form = form();
        form.absorb(vec![Event::Line("> 3 FG\\x03".to_string())]);
        form.absorb(exchange("< 2 0\\x03"));
        assert_eq!(
            form.log,
            vec!["> 3 FG\\x03".to_string(), format!("{query}  < 2 0\\x03")]
        );
        form.absorb(vec![Event::Line("> 5 M0,0\\x03".to_string())]);
        // 214 polls, some of them a batch apiece and some arriving together.
        for _ in 0..100 {
            form.absorb(exchange("< 2 1\\x03"));
        }
        form.absorb((0..114).flat_map(|_| exchange("< 2 1\\x03")).collect());
        assert_eq!(
            form.log.last().unwrap(),
            &format!("{query}  < 2 1\\x03  (x 214)")
        );
        assert_eq!(form.log.len(), 4, "{:?}", form.log);
        // A different answer is a line of its own, and so is a failed read.
        form.absorb(exchange("< 2 0\\x03"));
        form.absorb(exchange("< failed: Timeout"));
        form.absorb(exchange("< failed: Timeout"));
        assert_eq!(
            &form.log[4..],
            &[
                format!("{query}  < 2 0\\x03"),
                format!("{query}  < failed: Timeout  (x 2)"),
            ]
        );
        // Anything between two exchanges keeps them apart.
        form.absorb(vec![Event::Line("x 6 0\\x03".to_string())]);
        form.absorb(exchange("< failed: Timeout"));
        assert_eq!(
            form.log.last().unwrap(),
            &format!("{query}  < failed: Timeout")
        );
        assert_eq!(form.log_text(), form.log.join("\n") + "\n");
    }

    /// What a report needs most is the start: the firmware, the setup and
    /// the marks. The middle of a long job is what is let go.
    #[test]
    fn the_head_of_the_log_is_never_lost() {
        let mut form = form();
        form.absorb(
            (0..5000)
                .map(|i| Event::Line(format!("line {i}")))
                .collect(),
        );
        assert_eq!(form.log.len(), MAX_LOG_LINES);
        for (i, line) in form.log.iter().enumerate().take(LOG_HEAD_LINES) {
            assert_eq!(*line, format!("line {i}"));
        }
        let kept = MAX_LOG_LINES - 1;
        assert_eq!(
            form.log[LOG_HEAD_LINES],
            format!("... {} lines left out ...", 5000 - kept)
        );
        assert_eq!(
            form.log[LOG_HEAD_LINES + 1],
            format!("line {}", 5000 - (kept - LOG_HEAD_LINES))
        );
        assert_eq!(form.log.last().unwrap(), "line 4999");
        assert_eq!(form.log_text(), form.log.join("\n") + "\n");

        // More later: still one marker, counting everything left out.
        form.absorb(
            (5000..5010)
                .map(|i| Event::Line(format!("line {i}")))
                .collect(),
        );
        assert_eq!(form.log.len(), MAX_LOG_LINES);
        assert_eq!(form.log[0], "line 0");
        assert_eq!(
            form.log[LOG_HEAD_LINES],
            format!("... {} lines left out ...", 5010 - kept)
        );
        assert_eq!(
            form.log
                .iter()
                .filter(|l| l.ends_with("left out ..."))
                .count(),
            1
        );
        assert_eq!(form.log.last().unwrap(), "line 5009");
        assert_eq!(form.log_text(), form.log.join("\n") + "\n");
    }

    #[test]
    fn no_two_buttons_in_the_dialog_touch() {
        let mut ed = opened();
        let shot = Harness::new().settled(&mut ed);
        let mut buttons = shot.buttons.clone();
        assert_eq!(buttons.len(), 3, "{:?}", shot.words());
        buttons.sort_by(|a, b| a.left().total_cmp(&b.left()));
        assert!(buttons[0].contains(shot.at("Close")));
        assert!(buttons[1].contains(shot.at("Check connection")));
        assert!(buttons[2].contains(shot.at("Send")));
        for pair in buttons.windows(2) {
            assert!((pair[0].top() - pair[1].top()).abs() < 1.0, "one line");
            let gap = pair[1].left() - pair[0].right();
            assert!(
                gap >= crate::theme::metrics::BUTTON_GAP - 0.5,
                "two buttons are {gap} points apart"
            );
        }
    }

    #[test]
    fn pressing_send_asks_for_a_send_and_starts_nothing_itself() {
        let mut h = Harness::new();
        let mut ed = opened();
        h.press(&mut ed, "Send");
        if cfg!(windows) {
            assert_eq!(ed.cutter_request, Some(CutterRequest::Send));
        } else {
            assert_eq!(ed.cutter_request, None, "Send is live off Windows");
            assert!(h.settled(&mut ed).has(WINDOWS_ONLY));
        }
        assert!(ed.cutter.worker.is_none(), "the dialog started a worker");
        assert_eq!(ed.cutter.phase, CutterPhase::Idle);

        ed.cutter_request = None;
        h.press(&mut ed, "Check connection");
        if cfg!(windows) {
            assert_eq!(ed.cutter_request, Some(CutterRequest::Check));
        } else {
            assert_eq!(ed.cutter_request, None);
        }
        assert!(ed.cutter.worker.is_none());
    }

    /// The whole route from a started worker to an outcome on the form, with
    /// a machine that answers from a script and no window.
    #[test]
    fn a_check_runs_to_an_outcome_on_the_form() {
        struct Ready(Vec<Vec<u8>>);
        impl Link for Ready {
            fn write(&mut self, bytes: &[u8]) -> Result<(), LinkError> {
                match bytes {
                    b"FG\x03" => self.0.push(b"CAMEO V1.10\x03".to_vec()),
                    b"\x1b\x05" => self.0.push(b"0\x03".to_vec()),
                    _ => {}
                }
                Ok(())
            }
            fn read_reply(&mut self, _: std::time::Duration) -> Result<Vec<u8>, LinkError> {
                if self.0.is_empty() {
                    Err(LinkError::Timeout)
                } else {
                    Ok(self.0.remove(0))
                }
            }
            fn discard(&mut self, _: std::time::Duration) -> Result<Vec<u8>, LinkError> {
                Ok(self.0.drain(..).flatten().collect())
            }
        }
        let quick = Timing {
            poll: std::time::Duration::from_millis(1),
            ready: std::time::Duration::from_millis(50),
            marks: std::time::Duration::from_millis(5),
            reply: std::time::Duration::from_millis(5),
            settle: std::time::Duration::from_millis(1),
            drain: std::time::Duration::from_millis(1),
        };
        let mut form = form();
        form.begin(
            Work::Check,
            Box::new(|_log| Ok(Box::new(Ready(Vec::new())) as Box<dyn Link + Send>)),
            quick,
            || {},
        );
        assert_eq!(form.phase, CutterPhase::Checking);
        assert!(form.busy());
        // A second begin while one runs starts nothing.
        form.begin(
            Work::Check,
            Box::new(|_log| panic!("a second worker was started")),
            quick,
            || {},
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while form.worker.is_some() {
            assert!(
                std::time::Instant::now() < deadline,
                "the check never ended"
            );
            form.pump();
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert_eq!(form.phase, CutterPhase::Idle);
        assert_eq!(
            form.outcome,
            Some(Ok(
                "Connected. Firmware CAMEO V1.10. The cutter is ready.".to_string()
            ))
        );
        assert!(form.log[0].starts_with("Umber "));
        assert_eq!(form.log[1], "Check connection");
        assert!(
            form.log.iter().any(|l| l == "> 3 FG\\x03"),
            "{:?}",
            form.log
        );
        assert!(!form.busy());
    }

    #[test]
    fn the_card_names_the_machine_that_is_plugged_in() {
        let mut ed = opened();
        ed.cutter.devices = vec![plugged("113f", "a")];
        let shot = Harness::new().settled(&mut ed);
        assert!(shot.has("Silhouette Portrait 4"), "{:?}", shot.words());
        assert!(
            shot.has("Cuts up to 216 mm across. Mat: 8.5 by 12 inch."),
            "{:?}",
            shot.words()
        );
        assert!(shot.has(UNTRIED));
        assert!(!shot.has(NO_CUTTER));
        // And the job is the Portrait 4's: its own mat.
        let job = ed.cutter.plan_job(&ed.layers, &ed.doc).unwrap();
        assert!(job.setup_block().starts_with(b"TG11\x03"));
        assert_eq!(job.machine().name, "Portrait 4");
    }

    #[test]
    fn with_no_machine_the_card_says_so_and_nothing_can_be_sent() {
        let mut h = Harness::new();
        let mut ed = opened();
        ed.cutter.devices.clear();
        let shot = h.settled(&mut ed);
        assert!(shot.has(NO_CUTTER), "{:?}", shot.words());
        // The summary still counts the paths.
        assert!(shot.has("1 path, 203 mm of cutting"), "{:?}", shot.words());
        h.press(&mut ed, "Send");
        assert_eq!(ed.cutter_request, None, "Send is live with no machine");
        h.press(&mut ed, "Check connection");
        assert_eq!(ed.cutter_request, None, "Check is live with no machine");
    }

    #[test]
    fn a_silhouette_umber_does_not_know_is_named_and_not_driven() {
        let mut h = Harness::new();
        let mut ed = opened();
        ed.cutter.devices = vec![plugged("9999", "a")];
        let shot = h.settled(&mut ed);
        assert!(
            shot.has("Silhouette (model 0b4d:9999)"),
            "{:?}",
            shot.words()
        );
        assert_eq!(ed.cutter.machine(), None);
        h.press(&mut ed, "Send");
        assert_eq!(ed.cutter_request, None);
    }

    #[test]
    fn the_rails_reach_as_far_as_the_machine_does() {
        let mut h = Harness::new();
        let mut ed = opened();
        ed.cutter.cut.speed = 30;
        ed.cutter.cut.pressure = 33;
        h.settled(&mut ed);
        assert_eq!(ed.cutter.cut.speed, 30, "a Portrait 3 takes 30");
        // A Cameo 2 tops out at 10, and the figure is brought in to it.
        ed.cutter.devices = vec![plugged("112b", "a")];
        let shot = h.settled(&mut ed);
        assert_eq!(ed.cutter.cut.speed, 10);
        // It is not told about a mat and has no blade depth to set.
        assert!(shot.has(NO_MAT_COMMAND), "{:?}", shot.words());
        assert!(!shot.has("Set blade depth"), "{:?}", shot.words());
    }

    #[test]
    fn the_alignment_reaches_the_job() {
        let ed = opened();
        let mut f = form();
        let plain = f.plan_job(&ed.layers, &ed.doc).unwrap();
        f.nudge = (-10, 20);
        let moved = f.plan_job(&ed.layers, &ed.doc).unwrap();
        // A lean is a third figure and moves the paths again.
        f.lean = -8;
        let leant = f.plan_job(&ed.layers, &ed.doc).unwrap();
        assert_ne!(moved.path_blocks(), leant.path_blocks());
        assert!(
            send_header(&leant).contains(", leaning -0.8 mm right per 100 mm, "),
            "{}",
            send_header(&leant)
        );
        f.lean = 0;
        assert_ne!(plain.path_blocks(), moved.path_blocks());
        assert_eq!(plain.setup_block(), moved.setup_block());
        assert!(
            send_header(&moved).contains(
                ", moved -1.0 mm right and 2.0 mm down, leaning 0.0 mm right per 100 mm, "
            ),
            "{}",
            send_header(&moved)
        );
        // It is one figure for both roles.
        f.role = PathRole::Plot;
        assert_eq!(
            f.plan_job(&ed.layers, &ed.doc).unwrap().settings().nudge,
            (-10, 20)
        );
        // And the rails are on the dialog.
        let mut ed = opened();
        let shot = Harness::new().settled(&mut ed);
        assert!(
            shot.has("Move right") && shot.has("Move down") && shot.has("Lean right"),
            "{:?}",
            shot.words()
        );
    }

    #[test]
    fn the_machines_are_looked_for_once_a_second_and_never_under_a_job() {
        fn two() -> Vec<Device> {
            vec![plugged("113f", "a"), plugged("1137", "b")]
        }
        let mut f = CutterForm {
            scan: Some(two),
            ..CutterForm::default()
        };
        assert_eq!(f.machine(), None);
        assert_eq!(f.rescan(5.0), Some(SCAN_EVERY));
        assert_eq!(f.machine().map(|m| m.name), Some("Portrait 4"));
        // Not again until a second has gone.
        f.devices.clear();
        f.rescan(5.5);
        assert!(f.devices.is_empty());
        f.rescan(6.0);
        assert_eq!(f.devices.len(), 2);
        // A choice is kept, and is passed over while its machine is away.
        f.chosen = Some(f.devices[1].path.clone());
        assert_eq!(f.machine().map(|m| m.name), Some("Cameo 4"));
        f.devices.truncate(1);
        assert_eq!(f.machine().map(|m| m.name), Some("Portrait 4"));
        // Under a job nothing is looked for.
        f.devices.clear();
        f.phase = CutterPhase::Checking;
        assert_eq!(f.rescan(60.0), None);
        assert!(f.devices.is_empty());
        // And a form with no scanner, which is every test's, never looks.
        let mut quiet = CutterForm::default();
        assert_eq!(quiet.rescan(1.0), None);
    }

    #[test]
    fn two_machines_give_a_picker() {
        let mut ed = opened();
        ed.cutter.devices = vec![plugged("113f", "a"), plugged("113f", "b")];
        let shot = Harness::new().settled(&mut ed);
        assert!(shot.has("Silhouette Portrait 4 (1)"), "{:?}", shot.words());
    }
}
