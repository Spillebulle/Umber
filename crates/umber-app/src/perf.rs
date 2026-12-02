//! What a frame costs, and a run that says which part of it is slow.
//!
//! Nobody here owns the tablet Umber is slow on, and whoever does may have no
//! computer to plug it into. So the measurement is in the application: one
//! button in Settings, Performance, and a table small enough to photograph.
//!
//! **No drawing and no wgpu in here**, for the reason `inputlog` has none. The
//! frame loop supplies instants, this decides what they mean, and all of it is
//! tested without a window. `perfpage` draws it and `gpuclock` listens for the
//! graphics chip.
//!
//! # A run changes nothing, so it has nothing to put back
//!
//! [`Perf::begin`] answers a [`Plan`] for the frame about to be drawn, and the
//! frame is drawn *from the plan*: a camera of its own ([`View::camera`]), the
//! canvas left out, the interface left out. The editor's own camera, document,
//! history and settings are read and never written. However a run ends, and it
//! can end by finishing, by a press, by the window going, by another document
//! coming to the front or by nothing being drawn at all, the next plan is
//! [`Plan::SHIPPED`] and that is the whole of the restoring.
//!
//! # What the figures are
//!
//! * **CPU** is the time in `render` less the wait for a surface texture: the
//!   interface, its tessellation, the recording, and submit with present.
//! * **GPU** is from when the chip could have begun a frame to when it had
//!   finished: from the submission, or from the end of the frame before it
//!   where that is later. Submit-to-finished on its own counts a frame that
//!   queued behind another one twice. A chip that is faster than the screen may
//!   still be waiting for the screen inside it, so at the screen's own rate it
//!   is an upper bound.
//! * **Frames a second** is counted over the whole of a configuration's two
//!   seconds, from the start of its first frame to the start of the one after
//!   its last.

use std::time::{Duration, Instant};

use glam::Vec2;
use umber_core::Camera;

use crate::session::DocId;

/// One part of drawing a frame, in the order they happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Building the interface: `Context::run_ui`.
    Interface,
    /// Turning it into triangles, and uploading the textures it changed.
    Tessellate,
    /// Waiting for something to draw into. Long where the screen or the chip is
    /// what is holding Umber up, so it is never counted as work.
    Wait,
    /// Writing down what the chip is to do.
    Record,
    /// Handing that over, and asking for it to be shown.
    Submit,
}

impl Phase {
    pub const ALL: [Phase; 5] = [
        Phase::Interface,
        Phase::Tessellate,
        Phase::Wait,
        Phase::Record,
        Phase::Submit,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Phase::Interface => "Interface",
            Phase::Tessellate => "Triangles and uploads",
            Phase::Wait => "Waiting for the screen",
            Phase::Record => "Recording",
            Phase::Submit => "Submit and present",
        }
    }
}

/// One frame, in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Frame {
    /// Indexed by `Phase as usize`.
    pub phase: [f32; Phase::ALL.len()],
    /// From the start of drawing to the present, all of it.
    pub total: f32,
    /// What the chip spent. `None` until it says, and for ever where nothing was
    /// listening: see the module docs.
    pub gpu: Option<f32>,
}

impl Frame {
    /// Umber's own work, which is everything but the wait.
    pub fn cpu(&self) -> f32 {
        (self.total - self.phase[Phase::Wait as usize]).max(0.0)
    }
}

/// Marks taken through one frame. A handful of clock readings and no more,
/// because every frame Umber draws pays for them.
#[derive(Clone, Copy, Debug)]
pub struct Marks {
    started: Instant,
    last: Instant,
    phase: [f32; Phase::ALL.len()],
}

impl Marks {
    pub fn start(now: Instant) -> Self {
        Self {
            started: now,
            last: now,
            phase: [0.0; Phase::ALL.len()],
        }
    }

    /// Everything since the last mark was `phase`.
    pub fn mark(&mut self, phase: Phase, now: Instant) {
        self.phase[phase as usize] += millis(now.saturating_duration_since(self.last));
        self.last = now;
    }

    /// The last mark, which for a submission is where it began.
    pub fn last(&self) -> Instant {
        self.last
    }
}

/// A middle and a worst. Never a mean: one frame held up by a driver compiling
/// a shader moves a mean and is neither.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stat {
    pub median: f32,
    pub worst: f32,
}

/// How many frames are remembered.
///
/// Two seconds at 360 frames a second, and the settling either side of them.
pub const KEPT: usize = 1024;

/// The last [`KEPT`] frames. Fixed, because it is written on every frame drawn.
pub struct Ring {
    frames: Box<[Frame]>,
    /// How many have ever been pushed, which is also the next frame's serial.
    next: u64,
}

impl Default for Ring {
    fn default() -> Self {
        Self {
            frames: vec![Frame::default(); KEPT].into_boxed_slice(),
            next: 0,
        }
    }
}

impl Ring {
    fn push(&mut self, frame: Frame) -> u64 {
        let serial = self.next;
        self.frames[serial as usize % KEPT] = frame;
        self.next += 1;
        serial
    }

    /// The serial the next frame will have.
    pub fn next(&self) -> u64 {
        self.next
    }

    fn get_mut(&mut self, serial: u64) -> Option<&mut Frame> {
        let held = serial < self.next && self.next - serial <= KEPT as u64;
        held.then(|| &mut self.frames[serial as usize % KEPT])
    }

    /// The frames from serial `from` up to but not including `to`, less any too
    /// old to be held.
    fn span(&self, from: u64, to: u64) -> impl Iterator<Item = &Frame> {
        let to = to.min(self.next);
        let from = from.max(self.next.saturating_sub(KEPT as u64)).min(to);
        (from..to).map(|s| &self.frames[s as usize % KEPT])
    }

    /// The middle and the worst of one reading over a span, leaving out the
    /// frames that have none. Sorted in a fixed array, so it can be asked for
    /// while drawing.
    pub fn stat(&self, from: u64, to: u64, read: impl Fn(&Frame) -> Option<f32>) -> Option<Stat> {
        let mut held = [0.0f32; KEPT];
        let mut n = 0;
        for value in self.span(from, to).filter_map(read) {
            held[n] = value;
            n += 1;
        }
        let held = &mut held[..n];
        held.sort_unstable_by(f32::total_cmp);
        let worst = *held.last()?;
        let median = if n % 2 == 1 {
            held[n / 2]
        } else {
            (held[n / 2 - 1] + held[n / 2]) * 0.5
        };
        Some(Stat { median, worst })
    }
}

// ---------------------------------------------------------------------------
// The rate in the menu bar
// ---------------------------------------------------------------------------

/// Frames a second, counting only frames drawn one straight after another.
///
/// The loop sleeps between events, so the gap between two frames is mostly a
/// person thinking. The figure in the menu bar used to average those gaps: a tap
/// every quarter of a second read as four frames a second on a machine drawing
/// each of them in five milliseconds. A slow hand and a slow machine looked the
/// same, which is the one thing a figure like this has to tell apart.
#[derive(Clone, Copy, Debug, Default)]
struct Rate {
    frames: u32,
    spent: f32,
    shown: Option<f32>,
}

impl Rate {
    /// How many intervals in a row before there is a figure. One interval is
    /// the first frame after a sleep, with its caches cold.
    const ENOUGH: u32 = 4;
    /// How many are averaged over, about.
    const WINDOW: u32 = 60;

    fn straight_on(&mut self, interval: Duration) {
        self.frames += 1;
        self.spent += interval.as_secs_f32();
        if self.frames >= Self::ENOUGH && self.spent > 0.0 {
            self.shown = Some(self.frames as f32 / self.spent);
        }
        if self.frames >= Self::WINDOW {
            self.frames /= 2;
            self.spent *= 0.5;
        }
    }

    /// Umber slept. The figure standing is still the last true one.
    fn paused(&mut self) {
        self.frames = 0;
        self.spent = 0.0;
    }
}

/// Whether a frame began straight after the one before it, so that the time from
/// one to the next is what a frame costs.
///
/// Handling the events that piled up behind a slow frame takes a little while,
/// hence a tenth of that frame; the millisecond is for a fast one. Any more and
/// a fast machine woken by every report of a 125 Hz mouse reads as 125 frames a
/// second, which is the mouse.
fn straight_after(gap: Duration, before: Duration) -> bool {
    gap <= Duration::from_millis(1).max(before / 10)
}

// ---------------------------------------------------------------------------
// What a run switches
// ---------------------------------------------------------------------------

/// What draws the canvas for one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Canvas {
    Shipped,
    /// A flat colour. The pass is still there and draws nothing.
    Flat,
    /// The same shader built without wgpu's own checks. See
    /// `CanvasRenderer::unchecked_composite`.
    Unchecked,
}

/// Where the canvas is looked at from for one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    /// Where the artist left it.
    Kept,
    /// The middle of the document at one screen pixel to one of its own.
    Full,
    /// Nowhere near the document, so every pixel is the surround.
    Away,
}

impl View {
    /// The camera to draw with. **A copy**: the artist's is never written, which
    /// is what makes putting it back something that cannot be got wrong.
    ///
    /// `doc` is the document's size and `window` the surface's, in pixels.
    pub fn camera(self, kept: &Camera, doc: Vec2, window: Vec2) -> Camera {
        // Copied and then changed rather than spelled out, so a field the camera
        // grows later is carried across.
        let mut camera = *kept;
        match self {
            View::Kept => {}
            View::Full => {
                camera.center = doc * 0.5;
                camera.zoom = 1.0;
            }
            View::Away => {
                // Further than the document and the window are across together,
                // so no corner of either reaches the other whichever way up the
                // canvas is held.
                let reach = doc.length() + window.length() / camera.zoom;
                camera.center = Vec2::splat(-2.0 * reach);
            }
        }
        camera
    }
}

/// One way of drawing, with one thing about it changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Config {
    Shipped,
    NoCanvas,
    NoInterface,
    Neither,
    FullSize,
    Away,
    Unchecked,
}

impl Config {
    /// The order they are run in, which is the order they are read in.
    pub const ALL: [Config; 7] = [
        Config::Shipped,
        Config::NoCanvas,
        Config::NoInterface,
        Config::Neither,
        Config::FullSize,
        Config::Away,
        Config::Unchecked,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Config::Shipped => "As it is",
            Config::NoCanvas => "Without the canvas",
            Config::NoInterface => "Without the interface",
            Config::Neither => "Without either",
            Config::FullSize => "Canvas at 100%",
            Config::Away => "Canvas out of view",
            Config::Unchecked => "Canvas without shader checks",
        }
    }

    fn plan(self) -> Plan {
        let shipped = Plan {
            live: true,
            ..Plan::SHIPPED
        };
        match self {
            Config::Shipped => shipped,
            Config::NoCanvas => Plan {
                canvas: Canvas::Flat,
                ..shipped
            },
            Config::NoInterface => Plan {
                interface: false,
                ..shipped
            },
            Config::Neither => Plan {
                canvas: Canvas::Flat,
                interface: false,
                ..shipped
            },
            Config::FullSize => Plan {
                view: View::Full,
                ..shipped
            },
            Config::Away => Plan {
                view: View::Away,
                ..shipped
            },
            Config::Unchecked => Plan {
                canvas: Canvas::Unchecked,
                ..shipped
            },
        }
    }
}

/// How to draw one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    /// A run is under way, whatever this frame of it is for.
    pub live: bool,
    /// Build the interface and draw it.
    pub interface: bool,
    pub canvas: Canvas,
    pub view: View,
}

impl Plan {
    /// Every frame there is outside a run.
    pub const SHIPPED: Plan = Plan {
        live: false,
        interface: true,
        canvas: Canvas::Shipped,
        view: View::Kept,
    };
}

// ---------------------------------------------------------------------------
// The run
// ---------------------------------------------------------------------------

/// An ordinary frame saying what comes next, drawn for this long. It is also
/// what the last configuration's frames finish behind.
const ANNOUNCE: Duration = Duration::from_millis(400);
/// Drawn and not counted, so that what is counted has nothing of the last
/// configuration left in the queue, and no shader still being built.
const SETTLE: Duration = Duration::from_millis(300);
/// At least this many frames are not counted, because at four frames a second
/// [`SETTLE`] is one of them and three can be in flight.
const SETTLE_FRAMES: u32 = 4;
const MEASURE: Duration = Duration::from_secs(2);
/// And at least this many are, so a middle is a middle.
const MEASURE_FRAMES: u32 = 5;
/// No configuration may hold the machine longer than this, however slow.
const MEASURE_LIMIT: Duration = Duration::from_secs(10);
/// Frames in a row that had nothing to draw into before the run gives up. A
/// window that is hidden answers at once, and drawing nothing for ever is a run
/// that never ends.
const HIDDEN: u32 = 20;

/// What has to stay the same for the configurations to be about one thing.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ground {
    pub document: DocId,
    /// The window, in pixels.
    pub window: (u32, u32),
    /// Pixels to a point.
    pub scale: f32,
}

/// Why a run ended without a table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// Somebody pressed something.
    Pressed,
    /// The window was put away, or lost the keyboard.
    Away,
    /// Another document, or a window of another size.
    Changed,
}

impl Stop {
    pub fn sentence(self) -> &'static str {
        match self {
            Stop::Pressed => "Stopped. Nothing was changed.",
            Stop::Away => "Stopped, because Umber was not in front. Nothing was changed.",
            Stop::Changed => "Stopped, because the window or the document changed. Start it again.",
        }
    }
}

/// Why a run may not begin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Busy {
    /// A stroke, or any other press on the canvas.
    Drawing,
    /// Something picked up with the transform tool and not put down.
    Transform,
    /// A document being read for an automatic copy, which is work on the chip
    /// that nobody is measuring.
    Saving,
    /// A document being opened, which would come to the front half way through.
    Opening,
}

impl Busy {
    pub fn sentence(self) -> &'static str {
        match self {
            Busy::Drawing => "Finish the stroke first.",
            Busy::Transform => "Put down what you are moving first.",
            Busy::Saving => "Umber is saving a copy in the background. Try again in a moment.",
            Busy::Opening => "A document is being opened. Try again in a moment.",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Stage {
    Announce { since: Option<Instant> },
    Settle { since: Instant, frames: u32 },
    Measure { since: Instant, first: u64 },
}

/// One configuration's frames, waiting for the chip to finish the last of them.
#[derive(Clone, Copy, Debug)]
struct Closing {
    config: Config,
    from: u64,
    to: u64,
    spent: Duration,
}

struct Run {
    /// Known from the first frame: the button is pressed inside the interface,
    /// which has no window.
    ground: Option<Ground>,
    /// Index into [`Config::ALL`]. Past the end is the closing announcement.
    at: usize,
    stage: Stage,
    closing: Option<Closing>,
    hidden: u32,
    rows: Vec<Row>,
}

/// One line of the table.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub config: Config,
    pub frames: u64,
    pub per_second: f32,
    pub cpu: Stat,
    /// `None` where the chip never said it had finished.
    pub gpu: Option<Stat>,
    /// Start of drawing to the present, wait included.
    pub total: Stat,
    /// By `Phase as usize`.
    pub phases: [Stat; Phase::ALL.len()],
}

/// A finished run, with what it was about.
#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub ground: Ground,
    pub rows: Vec<Row>,
    /// Filled in by whoever can see them, in plain words: see
    /// [`crate::editor::Editor::begin_frame`].
    pub document: String,
}

/// What the graphics side turned out to be. Read once, when there is a device.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Machine {
    pub adapter: String,
    /// "Vulkan", and "in software" where there is no chip behind it.
    pub backend: String,
    pub driver: String,
    pub present: String,
    pub timestamps: bool,
    pub half_floats: bool,
}

/// What a press, a key or anything else is to a run. See [`Perf::input`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hand {
    /// A button, a finger or a pen going down, and which.
    Down(u64),
    /// And that one coming up.
    Up(u64),
    /// A key going down that is not a modifier.
    Key,
    /// The same key said again because it is still down.
    Again,
    /// A key coming up. Never swallowed: something may have been held by it
    /// since before the run.
    KeyUp,
    /// Moves, wheels and gestures, which are neither.
    Other,
    /// The window is going, or the keyboard has. Never swallowed.
    Leaving,
    /// Everything that is not the artist's hand. Never swallowed.
    Not,
}

/// Every frame's times, the rate in the menu bar, and the run if there is one.
#[derive(Default)]
pub struct Perf {
    pub frames: Ring,
    pub machine: Machine,
    rate: Rate,
    /// The start and the present of the last frame drawn.
    last: Option<(Instant, Instant)>,
    /// When the chip finished the last frame it told us about.
    gpu_free: Option<Instant>,
    /// Somebody is looking at the figures, so the chip is worth listening to.
    watched: bool,
    run: Option<Run>,
    /// What the last frame was drawn into.
    pub ground: Option<Ground>,
    /// Contacts down since a press stopped a run, whose moves and releases are
    /// the press's and not the canvas's.
    ///
    /// By name rather than by count: a palm that was already on the glass lifts
    /// as well, and that release is the interface's. Swallowed, it would leave
    /// a finger down for ever.
    held: Vec<u64>,
    /// The key that ended a run is still down, and repeating. Its repeats are
    /// the run's as the rest of a press is.
    key_held: bool,
    pub report: Option<Report>,
    /// Why the last run has no report.
    pub stopped: Option<Stop>,
    /// Copied off the report that is standing. Cleared with it.
    pub copied: Option<Result<(), String>>,
}

impl Perf {
    /// Frames a second while Umber was drawing without a pause, the last time it
    /// was. `None` until it has been.
    pub fn per_second(&self) -> Option<f32> {
        self.rate.shown
    }

    pub fn running(&self) -> bool {
        self.run.is_some()
    }

    /// The page is on screen this frame.
    pub fn watch(&mut self) {
        self.watched = true;
    }

    /// Whether to listen for the chip finishing, on the frame being drawn.
    pub fn listening(&self) -> bool {
        self.watched || self.running()
    }

    /// Start a run on the next frame. Whether one may is
    /// [`crate::editor::Editor::measure_busy`]'s.
    pub fn start(&mut self) {
        self.report = None;
        self.stopped = None;
        self.copied = None;
        self.run = Some(Run {
            ground: None,
            at: 0,
            stage: Stage::Announce { since: None },
            closing: None,
            hidden: 0,
            rows: Vec::with_capacity(Config::ALL.len()),
        });
    }

    /// End a run with nothing to show. Nothing where there is none.
    pub fn stop(&mut self, why: Stop) {
        if self.run.take().is_some() {
            self.stopped = Some(why);
        }
    }

    /// Put the table away.
    pub fn dismiss(&mut self) {
        self.report = None;
        self.copied = None;
    }

    /// What the run is doing, for somebody watching it: which of the
    /// configurations, out of how many, and which.
    pub fn progress(&self) -> Option<(usize, usize, Option<Config>)> {
        let run = self.run.as_ref()?;
        let of = Config::ALL.len();
        Some(((run.at + 1).min(of), of, Config::ALL.get(run.at).copied()))
    }

    /// Whether the shader without checks is wanted: from before the first frame
    /// that draws with it, so that building it is in nobody's time.
    pub fn wants_unchecked(&self) -> bool {
        self.run
            .as_ref()
            .is_some_and(|r| Config::ALL.get(r.at) == Some(&Config::Unchecked))
    }

    /// The configuration coming up cannot be drawn on this machine. It is left
    /// out of the table rather than filled in with something else.
    pub fn leave_out(&mut self) {
        if let Some(run) = self.run.as_mut() {
            run.at += 1;
            run.stage = Stage::Announce { since: None };
        }
    }

    /// Whether an event is the run's and nobody else's.
    ///
    /// A run draws a canvas that is not where the artist left it, so nothing
    /// done on the glass may reach it: every press ends the run, and what is
    /// left of that press goes with it.
    pub fn input(&mut self, hand: Hand) -> bool {
        match hand {
            Hand::Key => self.key_held = self.running(),
            Hand::Again if self.running() => self.key_held = true,
            Hand::KeyUp | Hand::Leaving => self.key_held = false,
            _ => {}
        }
        if hand == Hand::Again {
            return self.key_held;
        }
        if !self.running() && self.held.is_empty() {
            return false;
        }
        match hand {
            Hand::Not | Hand::KeyUp | Hand::Again => false,
            Hand::Leaving => {
                self.held.clear();
                self.stop(Stop::Away);
                false
            }
            Hand::Down(which) => {
                self.held.push(which);
                self.stop(Stop::Pressed);
                true
            }
            Hand::Up(which) => {
                let was = self.held.len();
                self.held.retain(|held| *held != which);
                self.held.len() != was
            }
            Hand::Key => {
                let was = self.running();
                self.stop(Stop::Pressed);
                was
            }
            Hand::Other => true,
        }
    }

    /// A frame is about to be drawn. Answers how.
    pub fn begin(&mut self, now: Instant, ground: Ground) -> Plan {
        // Said again by the page, every frame it is drawn.
        self.watched = false;
        self.ground = Some(ground);

        let before = self.last.take();
        if let Some((started, shown)) = before
            && !self.running()
        {
            let gap = now.saturating_duration_since(shown);
            if straight_after(gap, shown.saturating_duration_since(started)) {
                self.rate
                    .straight_on(now.saturating_duration_since(started));
            } else {
                self.rate.paused();
            }
        }

        let next = self.frames.next();
        let Some(run) = self.run.as_mut() else {
            return Plan::SHIPPED;
        };
        if *run.ground.get_or_insert(ground) != ground {
            self.stop(Stop::Changed);
            return Plan::SHIPPED;
        }

        // Each stage hands over to the next on the frame that finds it done, so
        // a frame is always drawn under one stage from beginning to end.
        match run.stage {
            Stage::Announce { since } => {
                let since = since.unwrap_or(now);
                run.stage = Stage::Announce { since: Some(since) };
                if now.saturating_duration_since(since) >= ANNOUNCE {
                    if let Some(closing) = run.closing.take()
                        && let Some(row) = row(&self.frames, closing)
                    {
                        run.rows.push(row);
                    }
                    if run.at >= Config::ALL.len() {
                        let rows = std::mem::take(&mut run.rows);
                        self.run = None;
                        self.report = Some(Report {
                            ground,
                            rows,
                            document: String::new(),
                        });
                        return Plan::SHIPPED;
                    }
                    run.stage = Stage::Settle {
                        since: now,
                        frames: 0,
                    };
                }
            }
            Stage::Settle { since, frames } => {
                if frames >= SETTLE_FRAMES && now.saturating_duration_since(since) >= SETTLE {
                    run.stage = Stage::Measure {
                        since: now,
                        first: next,
                    };
                }
            }
            Stage::Measure { since, first } => {
                let spent = now.saturating_duration_since(since);
                let enough = next - first >= u64::from(MEASURE_FRAMES);
                if spent >= MEASURE_LIMIT || (spent >= MEASURE && enough) {
                    run.closing = Some(Closing {
                        config: Config::ALL[run.at],
                        from: first,
                        to: next,
                        spent,
                    });
                    run.at += 1;
                    run.stage = Stage::Announce { since: Some(now) };
                }
            }
        }

        match run.stage {
            Stage::Announce { .. } => Plan {
                live: true,
                ..Plan::SHIPPED
            },
            Stage::Settle { .. } | Stage::Measure { .. } => Config::ALL[run.at].plan(),
        }
    }

    /// The frame begun was drawn and shown. Answers its serial, to be handed
    /// back with the instant the chip finishes it.
    pub fn end(&mut self, marks: Marks) -> u64 {
        self.last = Some((marks.started, marks.last));
        if let Some(run) = self.run.as_mut() {
            run.hidden = 0;
            if let Stage::Settle { frames, .. } = &mut run.stage {
                *frames += 1;
            }
        }
        self.frames.push(Frame {
            phase: marks.phase,
            total: millis(marks.last.saturating_duration_since(marks.started)),
            gpu: None,
        })
    }

    /// The frame begun had nothing to be drawn into.
    pub fn skipped(&mut self) {
        let Some(run) = self.run.as_mut() else { return };
        run.hidden += 1;
        if run.hidden >= HIDDEN {
            self.stop(Stop::Away);
        }
    }

    /// The chip finished frame `serial`, which was submitted at `submitted`.
    ///
    /// To be told in the order they were submitted, which is the order it
    /// finishes them. The moment is when somebody noticed, so it is never let
    /// go back behind the frame before.
    pub fn finished(&mut self, serial: u64, submitted: Instant, finished: Instant) {
        let began = self.gpu_free.map_or(submitted, |free| free.max(submitted));
        self.gpu_free = Some(self.gpu_free.map_or(finished, |free| free.max(finished)));
        if let Some(frame) = self.frames.get_mut(serial) {
            frame.gpu = Some(millis(finished.saturating_duration_since(began)));
        }
    }
}

fn row(frames: &Ring, c: Closing) -> Option<Row> {
    let stat = |read: &dyn Fn(&Frame) -> Option<f32>| frames.stat(c.from, c.to, read);
    let total = stat(&|f| Some(f.total))?;
    let cpu = stat(&|f| Some(f.cpu()))?;
    let gpu = stat(&|f| f.gpu);
    let mut phases = [total; Phase::ALL.len()];
    for phase in Phase::ALL {
        phases[phase as usize] = stat(&|f| Some(f.phase[phase as usize]))?;
    }
    Some(Row {
        config: c.config,
        frames: c.to - c.from,
        per_second: (c.to - c.from) as f32 / c.spent.as_secs_f32().max(1e-6),
        cpu,
        gpu,
        total,
        phases,
    })
}

fn millis(d: Duration) -> f32 {
    d.as_secs_f32() * 1000.0
}

// ---------------------------------------------------------------------------
// The text
// ---------------------------------------------------------------------------

/// A time as the table shows it.
pub fn ms(value: f32) -> String {
    if value >= 99.95 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

/// A rate as the table shows it. A decimal where a whole number would hide the
/// difference between 3.4 and 4.4, which is a fifth.
pub fn rate(value: f32) -> String {
    if value >= 19.95 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

/// Everything the table came from, for a bug report. No file and no document is
/// named in it.
pub fn details(machine: &Machine, report: &Report) -> String {
    use std::fmt::Write as _;
    let mut out = String::new();
    let (w, h) = report.ground.window;
    let yes = |b: bool| if b { "yes" } else { "no" };
    // Writing into a `String` cannot fail.
    let _ = writeln!(
        out,
        "Umber {} on {} {}",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    let _ = writeln!(out, "Graphics: {}, {}", machine.adapter, machine.backend);
    let _ = writeln!(out, "Driver: {}", machine.driver);
    let _ = writeln!(out, "Window: {w} x {h}, scale {:.2}", report.ground.scale);
    let _ = writeln!(out, "Present mode: {}", machine.present);
    let _ = writeln!(
        out,
        "Timestamps: {}. Half floats: {}",
        yes(machine.timestamps),
        yes(machine.half_floats)
    );
    let _ = writeln!(out, "Document: {}", report.document);
    let _ = writeln!(
        out,
        "\nMilliseconds, middle / worst. CPU leaves out the wait for the screen."
    );
    for row in &report.rows {
        let pair = |s: Stat| format!("{} / {}", ms(s.median), ms(s.worst));
        let _ = writeln!(
            out,
            "\n{}: {} frames a second, {} frames",
            row.config.label(),
            rate(row.per_second),
            row.frames
        );
        let gpu = row.gpu.map_or_else(|| "not reported".to_owned(), pair);
        let _ = writeln!(
            out,
            "  CPU {}, GPU {gpu}, whole frame {}",
            pair(row.cpu),
            pair(row.total)
        );
        for phase in Phase::ALL {
            let _ = writeln!(
                out,
                "  {}: {}",
                phase.label(),
                pair(row.phases[phase as usize])
            );
        }
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const GROUND: Ground = Ground {
        document: DocId::for_test(7),
        window: (1920, 1200),
        scale: 1.5,
    };

    fn at(base: Instant, ms: f32) -> Instant {
        base + Duration::from_secs_f32(ms / 1000.0)
    }

    /// Frames that take as long as they are told to, and a chip that finishes
    /// them `late` frames afterwards as a real one does.
    pub(crate) struct Loop {
        pub now: Instant,
        pub gpu_ms: f32,
        pub pending: std::collections::VecDeque<(u64, Instant, Instant)>,
        pub plans: Vec<Plan>,
    }

    impl Loop {
        pub fn new() -> Self {
            Self {
                now: Instant::now(),
                gpu_ms: 10.0,
                pending: Default::default(),
                plans: Vec::new(),
            }
        }

        /// One frame: 2 ms of interface, 1 of triangles, a wait long enough to
        /// make the frame as long as the chip is, 3 of recording, 1 of submit.
        pub fn frame(&mut self, perf: &mut Perf, ground: Ground) -> Plan {
            let plan = perf.begin(self.now, ground);
            self.plans.push(plan);
            let t = self.now;
            let mut marks = Marks::start(t);
            let wait = (self.gpu_ms - 7.0).max(0.0);
            let mut spent = 0.0;
            for (phase, cost) in [
                (Phase::Interface, 2.0),
                (Phase::Tessellate, 1.0),
                (Phase::Wait, wait),
                (Phase::Record, 3.0),
                (Phase::Submit, 1.0),
            ] {
                spent += cost;
                marks.mark(phase, at(t, spent));
            }
            let submitted = at(t, spent - 1.0);
            let serial = perf.end(marks);
            let free = self
                .pending
                .back()
                .map_or(submitted, |p| p.2.max(submitted));
            self.pending
                .push_back((serial, submitted, at(free, self.gpu_ms)));
            while self.pending.len() > 2 {
                let (serial, submitted, finished) = self.pending.pop_front().unwrap();
                perf.finished(serial, submitted, finished);
            }
            self.now = at(t, spent);
            plan
        }

        /// Frames until the run is over, refusing to go on for ever.
        pub fn finish(&mut self, perf: &mut Perf, ground: Ground) {
            for _ in 0..200_000 {
                if !perf.running() {
                    return;
                }
                self.frame(perf, ground);
            }
            panic!("the run never ended");
        }
    }

    /// A report with figures in it, for whoever draws one.
    pub(crate) fn a_report() -> (Machine, Report) {
        let mut perf = Perf::default();
        let mut frames = Loop::new();
        perf.start();
        // A different figure on every line, so one in the wrong place shows.
        while let Some((at, ..)) = perf.progress() {
            frames.gpu_ms = [236.4, 31.2, 221.8, 12.4, 301.5, 48.9, 97.3][at - 1];
            frames.frame(&mut perf, GROUND);
        }
        let mut report = perf.report.take().expect("a finished run has a report");
        report.document = "2048 x 2048, 1 layer, seen at 42%".to_owned();
        let machine = Machine {
            adapter: "Mali-G52 MC2".to_owned(),
            backend: "Vulkan".to_owned(),
            driver: "Mali-G52 MC2, v1.r32p1-01eac0.9f1a3f".to_owned(),
            present: "Fifo".to_owned(),
            timestamps: true,
            half_floats: true,
        };
        (machine, report)
    }

    #[test]
    fn every_list_is_in_the_order_its_indices_say() {
        // Exhaustive, so a phase or a configuration added to the enum and left
        // out of `ALL` is a build that fails or a test that does.
        for (i, phase) in Phase::ALL.into_iter().enumerate() {
            assert_eq!(phase as usize, i);
        }
        let place = |c: Config| match c {
            Config::Shipped => 0,
            Config::NoCanvas => 1,
            Config::NoInterface => 2,
            Config::Neither => 3,
            Config::FullSize => 4,
            Config::Away => 5,
            Config::Unchecked => 6,
        };
        for (i, config) in Config::ALL.into_iter().enumerate() {
            assert_eq!(place(config), i);
        }
    }

    #[test]
    fn a_middle_is_the_middle_and_a_worst_is_the_worst() {
        let mut ring = Ring::default();
        for total in [5.0, 1.0, 900.0, 2.0, 3.0] {
            ring.push(Frame {
                total,
                ..Frame::default()
            });
        }
        // A mean would be 182, which no frame of these took.
        let of = |from, to| ring.stat(from, to, |f| Some(f.total));
        assert_eq!(
            of(0, 5),
            Some(Stat {
                median: 3.0,
                worst: 900.0
            })
        );
        assert_eq!(
            of(0, 2),
            Some(Stat {
                median: 3.0,
                worst: 5.0
            })
        );
        assert_eq!(of(3, 3), None, "no frames is no figure, not a zero");
    }

    #[test]
    fn a_frame_the_chip_said_nothing_about_is_left_out_rather_than_counted_as_free() {
        let mut ring = Ring::default();
        for gpu in [None, Some(40.0), None, None, Some(50.0)] {
            ring.push(Frame {
                gpu,
                ..Frame::default()
            });
        }
        let stat = ring.stat(0, 5, |f| f.gpu).unwrap();
        assert_eq!((stat.median, stat.worst), (45.0, 50.0));
    }

    #[test]
    fn the_ring_forgets_its_oldest_and_answers_for_the_rest() {
        let mut ring = Ring::default();
        for i in 0..KEPT + 10 {
            ring.push(Frame {
                total: i as f32,
                ..Frame::default()
            });
        }
        assert!(ring.get_mut(9).is_none(), "ten have gone");
        assert_eq!(ring.get_mut(10).unwrap().total, 10.0);
        assert!(ring.get_mut(KEPT as u64 + 10).is_none(), "not drawn yet");
        assert_eq!(ring.span(0, u64::MAX).count(), KEPT);
        // Asked for a span that has partly gone, it answers with what is left.
        let stat = ring.stat(0, 13, |f| Some(f.total)).unwrap();
        assert_eq!((stat.median, stat.worst), (11.0, 12.0));
    }

    #[test]
    fn a_frame_is_charged_from_when_the_chip_was_free_for_it() {
        let base = Instant::now();
        let mut perf = Perf::default();
        for _ in 0..3 {
            perf.end(Marks::start(base));
        }
        // Two submitted together, each 100 ms of work: the second waits behind
        // the first and is finished 200 ms after it was handed over.
        perf.finished(0, base, at(base, 100.0));
        perf.finished(1, base, at(base, 200.0));
        // And one after a rest, which the rest is no part of.
        perf.finished(2, at(base, 900.0), at(base, 1000.0));
        for serial in 0..3 {
            let gpu = perf.frames.get_mut(serial).unwrap().gpu.unwrap();
            assert!((gpu - 100.0).abs() < 0.1, "frame {serial} read {gpu}");
        }
    }

    /// The figure that started this: 3 to 5 frames a second, which a tap every
    /// quarter of a second on a fast machine produced as well as a slow one did.
    #[test]
    fn sleeping_between_taps_does_not_read_as_a_slow_machine() {
        let base = Instant::now();
        let mut perf = Perf::default();
        let mut now = base;
        let mut draw = |perf: &mut Perf, gap: f32, takes: f32| {
            now = at(now, gap);
            perf.begin(now, GROUND);
            let mut marks = Marks::start(now);
            now = at(now, takes);
            marks.mark(Phase::Record, now);
            perf.end(marks);
        };
        for _ in 0..40 {
            draw(&mut perf, 245.0, 5.0);
        }
        // Nor does a mouse that speaks 125 times a second.
        for _ in 0..200 {
            draw(&mut perf, 3.0, 5.0);
        }
        assert_eq!(perf.per_second(), None, "nothing was drawn without a pause");

        // A drag on the same machine is the machine.
        for _ in 0..40 {
            draw(&mut perf, 0.2, 5.0);
        }
        let fast = perf.per_second().unwrap();
        assert!((fast - 192.0).abs() < 2.0, "read {fast}");
        // And goes on being what it said once the hand stops.
        draw(&mut perf, 5000.0, 5.0);
        assert_eq!(perf.per_second(), Some(fast));

        // A machine that really is slow says so, though its events piled up for
        // longer than a fast machine's whole frame.
        for _ in 0..80 {
            draw(&mut perf, 12.0, 250.0);
        }
        let slow = perf.per_second().unwrap();
        assert!((slow - 3.8).abs() < 0.1, "read {slow}");
    }

    /// A key held down says itself thirty times a second, and the run it ended
    /// is over by the second one.
    #[test]
    fn the_key_that_ends_a_run_does_nothing_else_until_it_is_let_go() {
        let mut perf = Perf::default();
        perf.start();
        assert!(perf.input(Hand::Key));
        assert!(!perf.running());
        assert!(perf.input(Hand::Again));
        assert!(perf.input(Hand::Again));
        assert!(!perf.input(Hand::Other), "the mouse is not the key");
        assert!(!perf.input(Hand::KeyUp), "a release always lands");
        assert!(!perf.input(Hand::Again));

        // Another key is the artist's, though the first is still down.
        perf.start();
        assert!(perf.input(Hand::Key));
        assert!(!perf.input(Hand::Key));
        assert!(!perf.input(Hand::Again));

        // One held since before the run does not end it, and does not come
        // back to life when something else does.
        perf.start();
        assert!(perf.input(Hand::Again));
        assert!(perf.running());
        perf.stop(Stop::Changed);
        assert!(perf.input(Hand::Again));
        assert!(!perf.input(Hand::Leaving));
        assert!(!perf.input(Hand::Again));
    }

    /// Two frames noticed the wrong way round cost what they cost, and the one
    /// after them is not charged for the time between.
    #[test]
    fn the_chip_is_never_free_earlier_than_it_was() {
        let base = Instant::now();
        let mut perf = Perf::default();
        perf.finished(0, base, at(base, 20.0));
        perf.finished(1, base, at(base, 10.0));
        assert_eq!(perf.gpu_free, Some(at(base, 20.0)));
    }

    #[test]
    fn a_run_draws_every_configuration_and_then_the_ordinary_frame() {
        let mut perf = Perf::default();
        let mut frames = Loop::new();
        assert_eq!(frames.frame(&mut perf, GROUND), Plan::SHIPPED);
        perf.start();
        frames.finish(&mut perf, GROUND);

        let report = perf.report.as_ref().expect("a table");
        let ran: Vec<Config> = report.rows.iter().map(|r| r.config).collect();
        assert_eq!(ran, Config::ALL);
        assert_eq!(report.ground, GROUND);
        assert_eq!(perf.stopped, None);
        for config in Config::ALL {
            assert!(
                frames.plans.contains(&config.plan()),
                "{config:?} was never drawn"
            );
        }
        // The frame that finds the run over is already an ordinary one.
        assert_eq!(*frames.plans.last().unwrap(), Plan::SHIPPED);
        assert_eq!(frames.frame(&mut perf, GROUND), Plan::SHIPPED);
    }

    /// Each figure is its own configuration's, with the frames either side of it
    /// left out. The chip is made slower for one of them and for nothing else.
    #[test]
    fn a_slow_configuration_is_slow_on_its_own_row_alone() {
        let mut perf = Perf::default();
        let mut frames = Loop::new();
        perf.start();
        while perf.running() {
            let next = perf.run.as_ref().unwrap();
            let slow = next.at == 4 && !matches!(next.stage, Stage::Announce { .. });
            frames.gpu_ms = if slow { 250.0 } else { 10.0 };
            frames.frame(&mut perf, GROUND);
        }
        for row in &perf.report.as_ref().unwrap().rows {
            let gpu = row.gpu.expect("the chip answered");
            let want = if row.config == Config::FullSize {
                250.0
            } else {
                10.0
            };
            assert!(
                (gpu.median - want).abs() < 0.5,
                "{:?} read {gpu:?}",
                row.config
            );
            assert!(
                (row.per_second - 1000.0 / want).abs() < 2.0,
                "{:?} read {} frames a second",
                row.config,
                row.per_second
            );
            // Seven milliseconds of work in each, and none of it the waiting.
            assert!((row.cpu.median - 7.0).abs() < 0.1, "{:?}", row.cpu);
            assert!(row.frames >= u64::from(MEASURE_FRAMES));
        }
    }

    /// What a driver does the first time it meets a configuration, building a
    /// shader or a texture for it, is not what a frame of it costs.
    #[test]
    fn the_first_frames_of_a_configuration_are_not_counted() {
        let mut perf = Perf::default();
        let mut frames = Loop::new();
        perf.start();
        let mut slow = 0;
        while perf.running() {
            let settling = matches!(
                perf.run.as_ref().unwrap().stage,
                Stage::Settle { frames, .. } if frames < SETTLE_FRAMES
            );
            slow += usize::from(settling);
            frames.gpu_ms = if settling { 90.0 } else { 10.0 };
            frames.frame(&mut perf, GROUND);
        }
        assert!(slow >= Config::ALL.len() * 3);
        for row in &perf.report.as_ref().unwrap().rows {
            assert!(row.total.worst < 10.5, "{:?} {:?}", row.config, row.total);
        }
    }

    #[test]
    fn a_machine_too_slow_to_count_five_frames_still_ends() {
        let mut perf = Perf::default();
        let mut frames = Loop::new();
        frames.gpu_ms = 4000.0;
        perf.start();
        let began = frames.now;
        frames.finish(&mut perf, GROUND);
        assert_eq!(perf.report.as_ref().unwrap().rows.len(), Config::ALL.len());
        let took = frames.now - began;
        assert!(took < Duration::from_secs(7 * 60), "took {took:?}");
    }

    /// Whatever ends it, the next frame is an ordinary one and there is no table.
    #[test]
    fn every_way_of_stopping_leaves_the_ordinary_frame() {
        type End = fn(&mut Perf);
        let ends: [(Stop, End); 5] = [
            (Stop::Pressed, |p| assert!(p.input(Hand::Down(1)))),
            (Stop::Pressed, |p| assert!(p.input(Hand::Key))),
            (Stop::Away, |p| assert!(!p.input(Hand::Leaving))),
            (Stop::Away, |p| (0..HIDDEN).for_each(|_| p.skipped())),
            (Stop::Changed, |p| {
                p.begin(
                    Instant::now(),
                    Ground {
                        document: DocId::for_test(8),
                        ..GROUND
                    },
                );
            }),
        ];
        // At the start of the run, and inside a configuration that draws
        // neither the canvas nor the interface.
        for into in [Config::Shipped, Config::Neither] {
            for (why, end) in ends {
                let mut perf = Perf::default();
                let mut frames = Loop::new();
                perf.start();
                while frames.plans.last() != Some(&into.plan()) {
                    frames.frame(&mut perf, GROUND);
                }
                end(&mut perf);
                assert!(!perf.running(), "{why:?} did not stop it");
                assert_eq!(perf.stopped, Some(why));
                assert!(perf.report.is_none());
                assert!(!perf.wants_unchecked());
                assert_eq!(frames.frame(&mut perf, GROUND), Plan::SHIPPED);
            }
        }
    }

    #[test]
    fn a_window_that_changes_size_stops_the_run() {
        for ground in [
            Ground {
                window: (1200, 1920),
                ..GROUND
            },
            Ground {
                scale: 2.0,
                ..GROUND
            },
        ] {
            let mut perf = Perf::default();
            perf.start();
            perf.begin(Instant::now(), GROUND);
            assert_eq!(perf.begin(Instant::now(), ground), Plan::SHIPPED);
            assert_eq!(perf.stopped, Some(Stop::Changed));
        }
    }

    /// A frame with nothing to draw into is not a window that is hidden, so a
    /// few of them cost the run nothing.
    #[test]
    fn a_few_lost_frames_do_not_end_a_run() {
        let mut perf = Perf::default();
        let mut frames = Loop::new();
        perf.start();
        for _ in 0..5 {
            for _ in 0..HIDDEN - 1 {
                perf.skipped();
            }
            frames.frame(&mut perf, GROUND);
        }
        assert!(perf.running());
    }

    /// The press that stops a run is the run's whole, up to its release, and the
    /// one after it is the canvas's again.
    #[test]
    fn the_press_that_stops_a_run_never_reaches_the_canvas() {
        let mut perf = Perf::default();
        for hand in [
            Hand::Down(1),
            Hand::Up(1),
            Hand::Key,
            Hand::Again,
            Hand::KeyUp,
            Hand::Other,
            Hand::Leaving,
        ] {
            assert!(!perf.input(hand), "{hand:?} was taken with no run");
        }

        perf.start();
        assert!(
            perf.input(Hand::Other),
            "a move over a canvas not where it was"
        );
        assert!(perf.running(), "and a move is not a press");
        assert!(!perf.input(Hand::Not));
        assert!(perf.input(Hand::Down(1)));
        assert!(!perf.running());
        assert!(perf.input(Hand::Other), "the drag after it");
        assert!(perf.input(Hand::Down(2)), "a second finger");
        assert!(!perf.input(Hand::Up(9)), "a palm that was there before");
        assert!(perf.input(Hand::Up(1)));
        assert!(perf.input(Hand::Other), "one is still down");
        assert!(perf.input(Hand::Up(2)));
        assert!(!perf.input(Hand::Other));
        assert!(!perf.input(Hand::Down(3)));

        // A release that never comes may not hold the canvas for ever.
        perf.start();
        assert!(perf.input(Hand::Down(4)));
        assert!(!perf.input(Hand::Leaving));
        assert!(!perf.input(Hand::Down(5)));
    }

    #[test]
    fn a_configuration_this_machine_cannot_draw_is_left_out() {
        let mut perf = Perf::default();
        let mut frames = Loop::new();
        perf.start();
        while perf.running() {
            if perf.wants_unchecked() {
                perf.leave_out();
            }
            frames.frame(&mut perf, GROUND);
        }
        let ran: Vec<Config> = perf
            .report
            .as_ref()
            .unwrap()
            .rows
            .iter()
            .map(|r| r.config)
            .collect();
        assert_eq!(ran, Config::ALL[..6]);
        assert!(!frames.plans.contains(&Config::Unchecked.plan()));
    }

    #[test]
    fn the_shader_is_asked_for_before_anything_is_drawn_with_it() {
        let mut perf = Perf::default();
        let mut frames = Loop::new();
        perf.start();
        let mut asked = 0;
        while perf.running() {
            let plan = frames.frame(&mut perf, GROUND);
            if plan.canvas == Canvas::Unchecked {
                assert!(asked > 0, "drawn with on the frame it was first wanted");
            }
            asked += usize::from(perf.wants_unchecked());
        }
        assert!(asked > 0);
    }

    #[test]
    fn a_view_is_a_copy_and_away_is_away() {
        let mut kept = Camera::fit(Vec2::ONE, Vec2::ONE);
        kept.center = Vec2::new(300.0, 1700.0);
        kept.zoom = 0.02;
        let (doc, window) = (Vec2::new(2048.0, 900.0), Vec2::new(1920.0, 1200.0));
        let pivot = window * 0.5;
        let same = View::Kept.camera(&kept, doc, window);
        assert_eq!((same.center, same.zoom), (kept.center, kept.zoom));

        let full = View::Full.camera(&kept, doc, window);
        assert_eq!(full.zoom, 1.0);
        assert_eq!(full.doc_to_screen(doc * 0.5, pivot), pivot);

        // Out at every zoom there is, the widest included: the corner of the
        // window nearest the document is still short of it.
        for zoom in [Camera::MIN_ZOOM, 0.4, 1.0, Camera::MAX_ZOOM] {
            let away = View::Away.camera(&Camera { zoom, ..kept }, doc, window);
            for corner in [Vec2::ZERO, window, Vec2::new(window.x, 0.0)] {
                let at = away.screen_to_doc(corner, pivot);
                assert!(at.x < 0.0 && at.y < 0.0, "{at} at zoom {zoom}");
            }
        }
    }

    #[test]
    fn the_details_say_everything_the_table_does_and_more() {
        let (machine, report) = a_report();
        let text = details(&machine, &report);
        for config in Config::ALL {
            assert!(text.contains(config.label()), "{config:?} is not in it");
        }
        for phase in Phase::ALL {
            assert!(text.contains(phase.label()));
        }
        for said in [
            "Mali-G52 MC2",
            "Vulkan",
            "r32p1",
            "1920 x 1200, scale 1.50",
            "Fifo",
            "2048 x 2048",
            env!("CARGO_PKG_VERSION"),
        ] {
            assert!(text.contains(said), "{said:?} is not in it");
        }
    }

    #[test]
    fn a_figure_keeps_the_digit_that_matters() {
        assert_eq!(rate(3.44), "3.4");
        assert_eq!(rate(59.94), "60");
        assert_eq!(ms(236.4), "236");
        assert_eq!(ms(7.04), "7.0");
    }
}
