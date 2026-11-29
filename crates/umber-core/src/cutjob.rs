//! What a cutter is sent: vector paths turned into the machine's own commands.
//!
//! This is the pure half of sending a job, bytes and nothing else. No USB, no
//! thread, no window: the device code takes the blocks this module builds and
//! writes them one at a time. Keeping the encoding here is what lets every byte
//! a blade will follow be pinned by a test that needs no machine, and the tests
//! below compare literal byte strings for exactly that reason. A command that
//! reads better but is not what the machine expects is a cut in the wrong place,
//! so nothing here is to be "tidied".
//!
//! The protocol is the Silhouette one (GPGL). A command is ASCII text ended by
//! ETX, a point is sent **y first** as whole machine units of a twentieth of a
//! millimetre, and with marks the origin is the registration square rather than
//! the page corner, because the machine has measured where the square really
//! sits and moves everything by the difference.
//!
//! Three decisions worth knowing:
//!
//! - **The job is planned whole before a byte is built.** A path that would
//!   leave the cut area refuses the *job* rather than being skipped, because a
//!   sheet with one sticker not cut is a sheet thrown away, and the artist
//!   should be told before the blade comes down rather than after.
//! - **Closed paths are cut smallest first.** A hole inside a shape has to be
//!   cut while the shape is still held by the sheet around it; cut the outline
//!   first and the piece can shift under the blade. Sorting by area is the
//!   ordinary approximation of "inside first", and it needs no containment test.
//! - **Points are counted as they will be sent**, passes included, because
//!   [`MAX_POINTS`] is a bound on what the machine is handed, not on what is
//!   drawn.

use glam::Vec2;

use crate::document::Document;
use crate::layer::LayerStack;
use crate::machine::{Family, Machine, Mat};
use crate::sheet::{Marks, mm_per_pixel};
use crate::trace::ring_area;
use crate::vector::{Path, PathRole};

/// Machine units in a millimetre.
pub const UNITS_PER_MM: f32 = 20.0;
/// The byte that ends every command.
pub const ETX: u8 = 0x03;
/// How far a flattened curve may stray from the true one. A machine unit is
/// 0.05 mm, so a finer flattening would only produce points the rounding merges.
pub const FLATTEN_MM: f32 = 0.05;
/// The most points one job may send, passes included.
pub const MAX_POINTS: usize = 200_000;
/// The most bytes in one write to the machine.
pub const BLOCK_BYTES: usize = 1024;

/// Half a machine unit: a point drawn exactly on a boundary is admitted, and
/// floating point a hair past it is not a reason to refuse the job.
const EDGE_MM: f32 = 0.5 / UNITS_PER_MM;

/// What the machine is asked to do with the paths.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct JobSettings {
    /// Which paths are sent.
    pub role: PathRole,
    /// Whether the machine reads the registration marks first.
    pub use_marks: bool,
    /// Blade or pen force, from 1 to the machine's `max_pressure`.
    pub pressure: u8,
    /// From 1 to the machine's `max_speed`: 30 or 10.
    pub speed: u8,
    /// How many times every path is followed, `1..=5`.
    pub passes: u8,
    /// Whether the sheet is stuck to a cutting mat rather than fed in bare.
    /// Which mat is the machine's to say ([`Machine::mat_for`]): it is sent
    /// as that mat's number, or `TG0` for none. A machine that is never told
    /// about a mat ignores this.
    pub mat: bool,
    /// The AutoBlade's depth, `0..=10`, or `None` to leave the blade as it
    /// was last set. Sent only for a cut: a pen has no blade.
    pub depth: Option<u8>,
    /// How far every point is moved, right and down, in tenths of a
    /// millimetre, each within [`MAX_NUDGE`].
    ///
    /// A machine finds the marks with a sensor that sits beside the blade,
    /// and how far beside is a property of the one machine: the reference
    /// implementation has the same pair of offsets for the same reason, and
    /// Silhouette Studio calls it calibration. The first cut on a Portrait 4
    /// landed to the right of its print. Zero is the exact identity.
    pub nudge: (i16, i16),
    /// How far a cut is moved to the right for every 100 mm it lies below
    /// the top of the cut area, in tenths of a millimetre, within
    /// [`MAX_LEAN`]. Negative leans left.
    ///
    /// This is what the first real cut asked for. On a Portrait 4 the cut
    /// was right at the top of the sheet and further to the right the
    /// further down it went, which no single move corrects: it is a lean,
    /// and the nudge above is a slide. Why the machine leans is not known.
    /// Zero is the exact identity.
    pub lean: i16,
}

/// The furthest a job may be nudged either way, in tenths of a millimetre.
pub const MAX_NUDGE: i16 = 100;

/// The most a job may lean either way: 5 mm for every 100 mm down, in tenths
/// of a millimetre.
pub const MAX_LEAN: i16 = 50;

impl JobSettings {
    /// The starting point for a role: a blade presses harder and moves slower
    /// than a pen. Ink is never sent, so it takes the gentler of the two rather
    /// than having no answer.
    pub fn new(role: PathRole) -> Self {
        let (pressure, speed) = match role {
            PathRole::Cut => (10, 5),
            PathRole::Plot | PathRole::Ink => (5, 8),
        };
        Self {
            role,
            use_marks: true,
            pressure,
            speed,
            passes: 1,
            mat: true,
            depth: None,
            nudge: (0, 0),
            lean: 0,
        }
    }

    /// The blade depth a job with these settings sends: the depth for a cut,
    /// and never one for a pen, whatever the field holds.
    pub fn blade_depth(&self) -> Option<u8> {
        match self.role {
            PathRole::Cut => self.depth,
            PathRole::Plot | PathRole::Ink => None,
        }
    }

    /// These settings inside what the machine accepts. A value it does not
    /// take is not something to send and hope.
    pub fn clamped(&self, machine: &Machine) -> JobSettings {
        JobSettings {
            pressure: self.pressure.clamp(1, machine.max_pressure),
            speed: self.speed.clamp(1, machine.max_speed),
            passes: self.passes.clamp(1, 5),
            nudge: (
                self.nudge.0.clamp(-MAX_NUDGE, MAX_NUDGE),
                self.nudge.1.clamp(-MAX_NUDGE, MAX_NUDGE),
            ),
            lean: self.lean.clamp(-MAX_LEAN, MAX_LEAN),
            // A machine whose blade is not set from here is not sent a depth.
            depth: if machine.autoblade {
                self.depth.map(|d| d.min(10))
            } else {
                None
            },
            ..*self
        }
    }
}

/// Why a job cannot be sent.
#[derive(Clone, Debug, PartialEq)]
pub enum JobRefusal {
    /// Nothing of this role survived to be sent.
    NoPaths(PathRole),
    /// Ink paths are for the canvas, not a machine.
    InkRole,
    /// A path leaves the rectangle between the registration marks.
    OutsideCutArea,
    /// A path leaves the page.
    OutsidePage,
    /// A path reaches past the widest the machine can cut.
    PageTooWide(&'static str, f32),
    /// Marks were asked for and this machine does not read them.
    NoMarkSensor(&'static str),
    /// Marks were asked for and this document has none.
    NoMarks,
    /// The alignment carries a path out of where the machine may cut.
    MovedOutside,
    /// More points than one job may send.
    TooManyPoints,
}

impl JobRefusal {
    /// What to tell somebody, in a sentence with no symbols in it.
    pub fn sentence(&self) -> String {
        match self {
            JobRefusal::NoPaths(role) => {
                let what = match role {
                    PathRole::Cut => "cut",
                    PathRole::Plot => "plot",
                    PathRole::Ink => "ink",
                };
                format!(
                    "There are no {what} paths to send. Draw one with the Path tool on a visible vector layer."
                )
            }
            JobRefusal::InkRole => {
                "Ink paths are drawn on the canvas and cannot be sent to a cutter. Choose Cut or Plot."
                    .to_string()
            }
            JobRefusal::OutsideCutArea => {
                "A path goes outside the area between the registration marks. Move it inside them and send again."
                    .to_string()
            }
            JobRefusal::OutsidePage => {
                "A path goes past the edge of the page or further than the machine can feed. Move it inside and send again."
                    .to_string()
            }
            JobRefusal::PageTooWide(name, width) => format!(
                "This reaches further across than the {name} can cut, which is {width} mm. Make it narrower and send again."
            ),
            JobRefusal::NoMarkSensor(name) => {
                format!("The {name} does not read registration marks. Send without them.")
            }
            JobRefusal::NoMarks => {
                "This document has no registration marks. Turn them on and print the sheet, or send without them."
                    .to_string()
            }
            JobRefusal::MovedOutside => {
                "With the cuts moved by the alignment, a path would leave the area the machine can cut. Bring Move right, Move down and Lean right closer to zero, or move the path further in."
                    .to_string()
            }
            JobRefusal::TooManyPoints => format!(
                "These paths are too detailed to send in one job. The cutter takes at most {MAX_POINTS} points."
            ),
        }
    }
}

/// The sheet a job is planned against, in millimetres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Page {
    pub size_mm: Vec2,
    pub mm_per_pixel: f32,
    /// Present only where the document asks for marks and its page can hold
    /// them, which is the same answer the sheet writer reaches.
    pub marks: Option<Marks>,
}

impl Page {
    pub fn of(doc: &Document) -> Page {
        let mm = mm_per_pixel(doc.dpi);
        Page {
            size_mm: doc.size.as_vec2() * mm,
            mm_per_pixel: mm,
            marks: if doc.marks {
                Marks::for_document(doc).ok()
            } else {
                None
            },
        }
    }
}

/// Every path of `role` on a visible vector layer, in stack order.
pub fn paths_of(stack: &LayerStack, role: PathRole) -> Vec<&Path> {
    stack
        .layers()
        .iter()
        .enumerate()
        .filter(|&(i, _)| stack.effective_visible(i))
        .filter_map(|(_, layer)| layer.vector())
        .flat_map(|v| v.paths())
        .filter(|p| match role {
            PathRole::Cut | PathRole::Plot => p.role == role,
            PathRole::Ink => false,
        })
        .collect()
}

/// A planned job: the paths as machine points, in the order they are sent.
#[derive(Clone, Debug, PartialEq)]
pub struct Job {
    settings: JobSettings,
    /// The machine the job was planned for.
    machine: Machine,
    /// The mat the machine is told about, where the sheet is on one.
    mat: Option<Mat>,
    /// Media size in machine units, `(length, width)`.
    media: (i64, i64),
    /// The span between the marks in machine units, `(y, x)`, where marks are used.
    span: Option<(i64, i64)>,
    /// The marks' arm length and line thickness in machine units, as printed.
    mark: (i64, i64),
    /// Each path's points in machine units, `(y, x)`, consecutive ones distinct.
    paths: Vec<Vec<(i64, i64)>>,
    length_mm: f32,
}

/// Plan a job, or say why it cannot be sent.
///
/// `paths` may hold paths of any role; only those of `settings.role` are
/// considered, so a caller can hand over everything it has.
///
/// **The job is planned for one machine.** How far across a point may be, how
/// long the media is, which mat is declared and what the force and speed are
/// clamped to are all that machine's, and the commands it is sent are its
/// family's. Planned for the wrong machine, a job is a blade sent past the bed
/// or a mat the machine does not have.
pub fn plan(
    paths: &[&Path],
    settings: &JobSettings,
    page: &Page,
    machine: &Machine,
) -> Result<Job, JobRefusal> {
    let settings = settings.clamped(machine);
    match settings.role {
        PathRole::Cut | PathRole::Plot => {}
        PathRole::Ink => return Err(JobRefusal::InkRole),
    }
    let marks = if settings.use_marks {
        if !machine.marks {
            return Err(JobRefusal::NoMarkSensor(machine.name));
        }
        let marks = page.marks.ok_or(JobRefusal::NoMarks)?;
        // The page admitted its marks without knowing the machine, so how far
        // apart the machine can find them is asked here.
        if marks.span.x > machine.width_mm {
            return Err(JobRefusal::PageTooWide(machine.name, machine.width_mm));
        }
        Some(marks)
    } else {
        None
    };
    let media_length_mm = page.size_mm.y.min(machine.length_mm);
    let width_mm = page.size_mm.x.min(machine.width_mm);

    // Where a point may be, where coordinates are counted from, and how far
    // they reach, all in millimetres.
    let (origin, extent) = match &marks {
        Some(m) => (m.origin(), m.span),
        None => (Vec2::ZERO, Vec2::new(width_mm, media_length_mm)),
    };
    let max_units = (
        (extent.y * UNITS_PER_MM).round() as i64,
        (extent.x * UNITS_PER_MM).round() as i64,
    );

    let tolerance_px = FLATTEN_MM / page.mm_per_pixel;
    let passes = usize::from(settings.passes);
    let mut closed: Vec<(f32, Vec<(i64, i64)>)> = Vec::new();
    let mut open: Vec<Vec<(i64, i64)>> = Vec::new();
    let mut sent = 0usize;
    let mut flat = Vec::new();
    for path in paths.iter().filter(|p| p.role == settings.role) {
        flat.clear();
        path.flatten(tolerance_px, &mut flat);
        for p in flat.iter_mut() {
            *p *= page.mm_per_pixel;
        }
        for &p in &flat {
            // Each test is written so that NaN fails it.
            if let Some(m) = &marks {
                let area = m.cut_area();
                let inside = p.x >= area.min.x - EDGE_MM
                    && p.y >= area.min.y - EDGE_MM
                    && p.x <= area.max.x + EDGE_MM
                    && p.y <= area.max.y + EDGE_MM;
                if !inside {
                    return Err(JobRefusal::OutsideCutArea);
                }
            } else {
                let on_page = p.x >= -EDGE_MM
                    && p.y >= -EDGE_MM
                    && p.x <= page.size_mm.x + EDGE_MM
                    && p.y <= media_length_mm + EDGE_MM;
                if !on_page {
                    return Err(JobRefusal::OutsidePage);
                }
                // With marks the page admitted them, so the cut area already
                // fits the machine; without, only a path can say it is too wide.
                if p.x > width_mm + EDGE_MM {
                    return Err(JobRefusal::PageTooWide(machine.name, machine.width_mm));
                }
            }
        }

        // The nudge moves where the blade goes, after the paths have been
        // judged where they were drawn. A point it carries out of the area
        // refuses the job. Clamping it instead was the first version, and it
        // flattened the side of any shape near the edge against the boundary
        // with nothing said: a sheet spoilt to avoid a sentence.
        let nudge = Vec2::new(f32::from(settings.nudge.0), f32::from(settings.nudge.1)) * 0.1;
        // Millimetres to the right for each millimetre down. Measured from
        // the top of the area as drawn, so the top row never moves and the
        // nudge does not change how far anything leans.
        let lean = f32::from(settings.lean) * 0.1 / 100.0;
        let mut units: Vec<(i64, i64)> = Vec::with_capacity(flat.len());
        for &p in &flat {
            let drawn = p - origin;
            let q = (drawn + nudge + Vec2::new(drawn.y * lean, 0.0)) * UNITS_PER_MM;
            let (uy, ux) = (q.y.round() as i64, q.x.round() as i64);
            // One unit of grace, which is the rounding a point admitted on
            // the edge tolerance is allowed below.
            if uy < -1 || ux < -1 || uy > max_units.0 + 1 || ux > max_units.1 + 1 {
                return Err(JobRefusal::MovedOutside);
            }
            // Clamped because a point admitted on the edge tolerance can round
            // to one unit outside, and a blade is never sent past its media.
            let u = (uy.clamp(0, max_units.0), ux.clamp(0, max_units.1));
            if units.last() != Some(&u) {
                units.push(u);
            }
        }
        if units.len() < 2 {
            continue;
        }
        sent = sent.saturating_add(units.len().saturating_mul(passes));
        if sent > MAX_POINTS {
            return Err(JobRefusal::TooManyPoints);
        }
        if path.closed {
            closed.push((ring_area(&flat).abs(), units));
        } else {
            open.push(units);
        }
    }
    if closed.is_empty() && open.is_empty() {
        return Err(JobRefusal::NoPaths(settings.role));
    }
    // Stable, so equal areas keep the order they were drawn in.
    closed.sort_by(|a, b| a.0.total_cmp(&b.0));
    let paths: Vec<Vec<(i64, i64)>> = closed.into_iter().map(|(_, u)| u).chain(open).collect();

    let length_mm = paths
        .iter()
        .flat_map(|p| p.windows(2))
        .map(|w| {
            let d = Vec2::new((w[1].1 - w[0].1) as f32, (w[1].0 - w[0].0) as f32);
            d.length() / UNITS_PER_MM
        })
        .sum();

    let mat = if settings.mat {
        machine.mat_for((page.size_mm.x, page.size_mm.y))
    } else {
        None
    };
    Ok(Job {
        settings,
        machine: *machine,
        mat,
        media: (
            (media_length_mm * UNITS_PER_MM).round() as i64,
            (width_mm * UNITS_PER_MM).round() as i64,
        ),
        span: marks.map(|m| {
            (
                (m.span.y * UNITS_PER_MM).round() as i64,
                (m.span.x * UNITS_PER_MM).round() as i64,
            )
        }),
        mark: match &marks {
            Some(m) => (
                (m.arm * UNITS_PER_MM).round() as i64,
                (m.stroke() * UNITS_PER_MM).round() as i64,
            ),
            None => (0, 0),
        },
        paths,
        length_mm,
    })
}

/// Append one command and its terminator.
fn command(out: &mut Vec<u8>, text: &str) {
    out.extend_from_slice(text.as_bytes());
    out.push(ETX);
}

impl Job {
    /// Media, force, speed and the tool, sent before anything moves.
    ///
    /// **Three families, three blocks**, by an exhaustive match, and each is
    /// pinned as a literal. The Cameo 4's is what Umber has always sent. The
    /// other two are the reference implementation's commands for those
    /// machines, in its order, and nobody here has seen a machine take them.
    pub fn setup_block(&self) -> Vec<u8> {
        let s = &self.settings;
        let (len, wid) = self.media;
        let blade = match s.role {
            PathRole::Cut => true,
            PathRole::Plot | PathRole::Ink => false,
        };
        // The mat is the one thing here the reference sends differently with
        // and without one; what follows it is the same either way.
        let mat = match self.mat {
            Some(m) => format!("TG{}", m.code()),
            None => "TG0".to_string(),
        };
        let mut cmds: Vec<String> = Vec::new();
        match self.machine.family {
            Family::Cameo4 => {
                cmds.extend([
                    mat,
                    "FN0".to_string(),
                    "TB50,0".to_string(),
                    "\\0,0".to_string(),
                    format!("Z{len},{wid}"),
                ]);
                // A machine with two holders is told which one; the Portraits
                // have one and are not.
                if self.machine.selects_tool() {
                    cmds.push("J1".to_string());
                }
                cmds.extend([
                    format!("FX{},1", s.pressure),
                    format!("!{},1", s.speed),
                    // The blade sits behind the pen axis and has to be swung
                    // round a corner; a pen does not, and offsetting one
                    // draws every corner wrong.
                    if blade { "FC18,1,1" } else { "FC0,1,1" }.to_string(),
                    "FE0,1".to_string(),
                ]);
                // The AutoBlade's depth, last, where the reference sends it:
                // after the force, the speed, the offset and the lift.
                if let Some(d) = s.blade_depth() {
                    cmds.push(format!("TF{d},1"));
                }
            }
            Family::Cameo3 => {
                cmds.extend([
                    mat,
                    "FN0".to_string(),
                    "TB50,0".to_string(),
                    "\\0,0".to_string(),
                    format!("Z{len},{wid}"),
                    "J1".to_string(),
                    format!("!{},1", s.speed),
                    format!("FX{},1", s.pressure),
                ]);
                if !blade {
                    cmds.push("FC0,1,1".to_string());
                }
                cmds.push("FE0,1".to_string());
                // Corner sharpening, as the reference sends it with its own
                // defaults: off for a pen, a tenth of a millimetre at each
                // end of a corner for a blade.
                if blade {
                    cmds.extend([
                        "FF1,0,1".to_string(),
                        "FF1,1,1".to_string(),
                        "FC0,1,1".to_string(),
                        "FC18,1,1".to_string(),
                    ]);
                } else {
                    cmds.extend(["FF0,0,1".to_string(), "FF0,0,1".to_string()]);
                }
                if let Some(d) = s.blade_depth() {
                    cmds.push(format!("TF{d},1"));
                }
            }
            Family::Older => {
                cmds.extend([
                    // Media 300 is the reference's "custom": take the force
                    // and speed that follow rather than a preset's.
                    "FW300".to_string(),
                    format!("!{}", s.speed),
                    format!("FX{}", s.pressure),
                    if blade { "FC18" } else { "FC0" }.to_string(),
                ]);
                // The Portrait 2 is the one older machine with an AutoBlade,
                // and it needs its tool selected before the depth takes.
                if let Some(d) = s.blade_depth() {
                    cmds.extend(["J1".to_string(), format!("TF{d},1")]);
                }
                cmds.extend([
                    // Track enhancing off.
                    "FY1".to_string(),
                    "FN0".to_string(),
                    "TB50,0".to_string(),
                    // The head is not lifted between paths.
                    "FE0,0".to_string(),
                ]);
            }
        }
        let mut out = Vec::new();
        for c in &cmds {
            command(&mut out, c);
        }
        out
    }

    /// The cutting area, for the machines that are told it after the marks
    /// have been found rather than before. `None` for the rest, whose setup
    /// block already carried it.
    ///
    /// With marks the area is the span between them, because the machine has
    /// by then moved its origin to the first mark.
    pub fn area_block(&self) -> Option<Vec<u8>> {
        match self.machine.family {
            Family::Cameo4 | Family::Cameo3 => None,
            Family::Older => {
                let (len, wid) = self.span.unwrap_or(self.media);
                let mut out = Vec::new();
                for c in [
                    "\\0,0".to_string(),
                    format!("Z{len},{wid}"),
                    "L0".to_string(),
                    "FE0,0".to_string(),
                    "FF0,0,0".to_string(),
                ] {
                    command(&mut out, &c);
                }
                Some(out)
            }
        }
    }

    /// The machine the job was planned for.
    pub fn machine(&self) -> &Machine {
        &self.machine
    }

    /// The mat the machine is told the sheet is on, where it is told.
    pub fn mat(&self) -> Option<Mat> {
        self.mat
    }

    /// The search for the registration marks, ending with the command that
    /// tells the machine how far apart they are. `None` for a job without marks.
    pub fn marks_block(&self) -> Option<Vec<u8>> {
        let (y, x) = self.span?;
        // What was printed, which is the sheet's to say: a search for marks
        // of another length than the ones on the paper is a search that fails.
        let (arm, stroke) = self.mark;
        let mut out = Vec::new();
        for c in [
            "TB99".to_string(),
            "TB52,2".to_string(),
            format!("TB51,{arm}"),
            format!("TB53,{stroke}"),
            "TB55,1".to_string(),
            format!("TB123,{y},{x},0,0"),
        ] {
            command(&mut out, &c);
        }
        Some(out)
    }

    /// Every path, each followed whole `passes` times, cut into blocks of at
    /// most [`BLOCK_BYTES`] that each end on a command's ETX.
    pub fn path_blocks(&self) -> Vec<Vec<u8>> {
        let mut blocks = Vec::new();
        let mut block = Vec::new();
        let mut cmd = Vec::new();
        for path in &self.paths {
            for _ in 0..self.settings.passes {
                for (i, (y, x)) in path.iter().enumerate() {
                    cmd.clear();
                    let verb = if i == 0 { 'M' } else { 'D' };
                    command(&mut cmd, &format!("{verb}{y},{x}"));
                    if block.len() + cmd.len() > BLOCK_BYTES {
                        blocks.push(std::mem::take(&mut block));
                    }
                    block.extend_from_slice(&cmd);
                }
            }
        }
        if !block.is_empty() {
            blocks.push(block);
        }
        blocks
    }

    /// Lift and go home.
    pub fn end_block(&self) -> Vec<u8> {
        let mut out = Vec::new();
        command(&mut out, "M0,0");
        out
    }

    /// Paths that will be sent, each counted once whatever the passes.
    pub fn path_count(&self) -> usize {
        self.paths.len()
    }

    /// How far the tool travels down over one pass of every path.
    pub fn length_mm(&self) -> f32 {
        self.length_mm
    }

    /// The settings the job was planned with, inside what the machine takes.
    pub fn settings(&self) -> JobSettings {
        self.settings
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vector::{Node, VectorObject};

    /// Every literal below was written against the Portrait 3, before a job
    /// was planned for a machine at all. The tests of other machines name
    /// theirs and call `super::plan`.
    fn plan(paths: &[&Path], settings: &JobSettings, page: &Page) -> Result<Job, JobRefusal> {
        super::plan(paths, settings, page, &Machine::PORTRAIT_3)
    }

    /// The brief's notation: `·` is ETX.
    fn etx(s: &str) -> Vec<u8> {
        s.replace('·', "\u{3}").into_bytes()
    }

    /// A4 at 25.4 dpi, so one document pixel is exactly one millimetre and
    /// every coordinate below can be read as millimetres.
    fn a4(marks: bool) -> Page {
        let mut doc = Document::new(210, 297).with_marks(marks);
        doc.dpi = 25.4;
        Page::of(&doc)
    }

    fn page_mm(w: u32, h: u32, marks: bool) -> Page {
        let mut doc = Document::new(w, h).with_marks(marks);
        doc.dpi = 25.4;
        Page::of(&doc)
    }

    fn path(role: PathRole, closed: bool, pts: &[(f32, f32)]) -> Path {
        Path {
            role,
            closed,
            nodes: pts
                .iter()
                .map(|&(x, y)| Node::corner(Vec2::new(x, y)))
                .collect(),
            ink: None,
        }
    }

    fn square(role: PathRole, lo: f32, hi: f32) -> Path {
        path(role, true, &[(lo, lo), (hi, lo), (hi, hi), (lo, hi)])
    }

    fn joined(job: &Job) -> Vec<u8> {
        job.path_blocks().concat()
    }

    fn cut(use_marks: bool) -> JobSettings {
        JobSettings {
            use_marks,
            ..JobSettings::new(PathRole::Cut)
        }
    }

    /// Every point of every path command, as machine units `(y, x)`.
    fn points(bytes: &[u8]) -> Vec<(i64, i64)> {
        bytes
            .split(|&b| b == ETX)
            .filter(|c| !c.is_empty())
            .map(|c| {
                let s = std::str::from_utf8(c).unwrap();
                assert!(s.starts_with('M') || s.starts_with('D'), "{s}");
                let (y, x) = s[1..].split_once(',').unwrap();
                (y.parse().unwrap(), x.parse().unwrap())
            })
            .collect()
    }

    #[test]
    fn a_square_becomes_these_exact_bytes() {
        let sq = square(PathRole::Cut, 20.0, 30.0);
        let job = plan(&[&sq], &JobSettings::new(PathRole::Cut), &a4(true)).unwrap();
        assert_eq!(
            job.setup_block(),
            etx("TG3·FN0·TB50,0·\\0,0·Z5940,4060·FX10,1·!5,1·FC18,1,1·FE0,1·")
        );
        assert_eq!(
            job.marks_block(),
            Some(etx(
                "TB99·TB52,2·TB51,400·TB53,10·TB55,1·TB123,5540,3800,0,0·"
            ))
        );
        assert_eq!(
            job.path_blocks(),
            vec![etx("M200,200·D200,400·D400,400·D400,200·D200,200·")]
        );
        assert_eq!(job.end_block(), etx("M0,0·"));
        assert_eq!(job.path_count(), 1);
        assert!((job.length_mm() - 40.0).abs() < 1e-3, "{}", job.length_mm());
    }

    #[test]
    fn without_marks_coordinates_are_from_the_page_corner() {
        let sq = square(PathRole::Cut, 20.0, 30.0);
        let job = plan(&[&sq], &cut(false), &a4(true)).unwrap();
        assert_eq!(job.marks_block(), None);
        assert_eq!(
            joined(&job),
            etx("M400,400·D400,600·D600,600·D600,400·D400,400·")
        );
    }

    #[test]
    fn a_plot_job_has_no_blade_offset() {
        let sq = square(PathRole::Plot, 20.0, 30.0);
        let job = plan(&[&sq], &JobSettings::new(PathRole::Plot), &a4(true)).unwrap();
        let setup = job.setup_block();
        assert_eq!(
            setup,
            etx("TG3·FN0·TB50,0·\\0,0·Z5940,4060·FX5,1·!8,1·FC0,1,1·FE0,1·")
        );
        assert!(!setup.windows(4).any(|w| w == b"FC18"));
    }

    #[test]
    fn a_job_on_a_mat_says_so() {
        let sq = square(PathRole::Cut, 20.0, 30.0);
        let on = JobSettings::new(PathRole::Cut);
        assert!(
            on.mat,
            "a sheet is stuck to the mat unless the artist says not"
        );
        let job = plan(&[&sq], &on, &a4(true)).unwrap();
        // The reference's command for the Portrait's 8 by 12 inch mat.
        assert_eq!(
            job.setup_block(),
            etx("TG3·FN0·TB50,0·\\0,0·Z5940,4060·FX10,1·!5,1·FC18,1,1·FE0,1·")
        );
        let bare = JobSettings { mat: false, ..on };
        let job = plan(&[&sq], &bare, &a4(true)).unwrap();
        assert_eq!(
            job.setup_block(),
            etx("TG0·FN0·TB50,0·\\0,0·Z5940,4060·FX10,1·!5,1·FC18,1,1·FE0,1·")
        );
        // A pen on bare paper is the same command.
        let sq = square(PathRole::Plot, 20.0, 30.0);
        let pen = JobSettings {
            mat: false,
            ..JobSettings::new(PathRole::Plot)
        };
        let job = plan(&[&sq], &pen, &a4(true)).unwrap();
        assert!(job.setup_block().starts_with(b"TG0\x03FN0\x03"));
        assert!(JobSettings::new(PathRole::Plot).mat);
    }

    #[test]
    fn a_cut_job_with_a_depth_says_so() {
        let sq = square(PathRole::Cut, 20.0, 30.0);
        let settings = JobSettings {
            depth: Some(3),
            ..JobSettings::new(PathRole::Cut)
        };
        let job = plan(&[&sq], &settings, &a4(true)).unwrap();
        // The reference sends TF last in the tool setup, after the force,
        // the speed, the blade offset and the lift.
        assert_eq!(
            job.setup_block(),
            etx("TG3·FN0·TB50,0·\\0,0·Z5940,4060·FX10,1·!5,1·FC18,1,1·FE0,1·TF3,1·")
        );
        // Zero is a depth, not "unset".
        let zero = JobSettings {
            depth: Some(0),
            ..settings
        };
        let job = plan(&[&sq], &zero, &a4(true)).unwrap();
        assert!(job.setup_block().ends_with(&etx("FE0,1·TF0,1·")));
        // Past the dial is the end of the dial.
        let deep = JobSettings {
            depth: Some(99),
            ..settings
        };
        let job = plan(&[&sq], &deep, &a4(true)).unwrap();
        assert!(job.setup_block().ends_with(&etx("FE0,1·TF10,1·")));
        assert_eq!(job.settings().depth, Some(10));
    }

    #[test]
    fn a_plot_job_never_sets_a_blade_depth() {
        let sq = square(PathRole::Plot, 20.0, 30.0);
        for depth in [None, Some(0), Some(3), Some(10), Some(200)] {
            let settings = JobSettings {
                depth,
                ..JobSettings::new(PathRole::Plot)
            };
            let job = plan(&[&sq], &settings, &a4(true)).unwrap();
            assert_eq!(
                job.setup_block(),
                etx("TG3·FN0·TB50,0·\\0,0·Z5940,4060·FX5,1·!8,1·FC0,1,1·FE0,1·"),
                "{depth:?}"
            );
            assert!(!job.setup_block().windows(2).any(|w| w == b"TF"));
        }
    }

    #[test]
    fn a_point_is_sent_y_first() {
        let line = path(PathRole::Cut, false, &[(10.0, 30.0), (50.0, 30.0)]);
        let job = plan(&[&line], &cut(false), &a4(false)).unwrap();
        assert_eq!(joined(&job), etx("M600,200·D600,1000·"));
    }

    #[test]
    fn passes_repeat_each_path_whole() {
        let a = path(PathRole::Cut, false, &[(10.0, 30.0), (50.0, 30.0)]);
        let b = path(PathRole::Cut, false, &[(10.0, 40.0), (20.0, 40.0)]);
        let settings = JobSettings {
            passes: 2,
            ..cut(false)
        };
        let job = plan(&[&a, &b], &settings, &a4(false)).unwrap();
        assert_eq!(
            joined(&job),
            etx("M600,200·D600,1000·M600,200·D600,1000·M800,200·D800,400·M800,200·D800,400·")
        );
        assert_eq!(job.path_count(), 2);
    }

    #[test]
    fn small_closed_paths_are_cut_before_large_ones() {
        let line = path(PathRole::Cut, false, &[(100.0, 200.0), (110.0, 200.0)]);
        let big = square(PathRole::Cut, 20.0, 80.0);
        let small = square(PathRole::Cut, 40.0, 50.0);
        // Wound the other way, so its signed area is negative: the order has
        // to be by size and not by sign.
        let mut mid = square(PathRole::Cut, 30.0, 60.0);
        mid.nodes.reverse();
        let job = plan(&[&line, &big, &mid, &small], &cut(false), &a4(false)).unwrap();
        let moves: Vec<(i64, i64)> = joined(&job)
            .split(|&b| b == ETX)
            .filter(|c| c.first() == Some(&b'M'))
            .flat_map(points)
            .collect();
        assert_eq!(
            moves,
            vec![(800, 800), (1200, 600), (400, 400), (4000, 2000)]
        );
    }

    #[test]
    fn a_curve_is_flattened_within_a_twentieth_of_a_millimetre() {
        let (c, r) = (Vec2::new(100.0, 100.0), 30.0f32);
        let k = 0.552_284_8 * r;
        let node = |at: Vec2, tangent: Vec2| Node {
            at,
            handle_in: -tangent * k,
            handle_out: tangent * k,
            pressure: 1.0,
        };
        let circle = Path {
            role: PathRole::Cut,
            closed: true,
            nodes: vec![
                node(c + Vec2::new(r, 0.0), Vec2::Y),
                node(c + Vec2::new(0.0, r), -Vec2::X),
                node(c + Vec2::new(-r, 0.0), -Vec2::Y),
                node(c + Vec2::new(0.0, -r), Vec2::X),
            ],
            ink: None,
        };
        let job = plan(&[&circle], &cut(false), &a4(false)).unwrap();
        let pts = points(&joined(&job));
        assert!(pts.len() > 16, "{}", pts.len());
        for (y, x) in pts {
            let p = Vec2::new(x as f32, y as f32) / UNITS_PER_MM;
            let off = (p.distance(c) - r).abs();
            assert!(off < 0.1, "{p:?} is {off} mm off the circle");
        }
    }

    #[test]
    fn blocks_never_split_a_command_and_never_exceed_the_limit() {
        let pts: Vec<(f32, f32)> = (0..600)
            .map(|i| {
                (
                    10.0 + (i % 150) as f32,
                    10.0 + (i / 150) as f32 * 0.5 + (i % 2) as f32,
                )
            })
            .collect();
        let long = path(PathRole::Cut, false, &pts);
        let settings = JobSettings {
            passes: 3,
            ..cut(false)
        };
        let job = plan(&[&long], &settings, &a4(false)).unwrap();
        let blocks = job.path_blocks();
        assert!(blocks.len() > 3, "{}", blocks.len());
        for b in &blocks {
            assert!(b.len() <= BLOCK_BYTES, "{}", b.len());
            assert_eq!(b.last(), Some(&ETX));
        }
        // The unsplit stream, rebuilt from the points it carries.
        let all = blocks.concat();
        let p = points(&all);
        let mut expect = Vec::new();
        for (i, (y, x)) in p.iter().enumerate() {
            let starts = i % (p.len() / 3) == 0;
            let cmd = if starts { 'M' } else { 'D' };
            expect.extend(format!("{cmd}{y},{x}\u{3}").into_bytes());
        }
        assert_eq!(all, expect);
        assert_eq!(p.len(), 3 * 600);
    }

    #[test]
    fn a_path_outside_the_cut_area_refuses_the_whole_job() {
        let inside = square(PathRole::Cut, 20.0, 30.0);
        let outside = square(PathRole::Cut, 5.0, 30.0);
        assert_eq!(
            plan(&[&inside, &outside], &cut(true), &a4(true)).unwrap_err(),
            JobRefusal::OutsideCutArea
        );
        // Exactly on the boundary is inside.
        let edge = path(
            PathRole::Cut,
            true,
            &[(10.0, 10.0), (200.0, 10.0), (200.0, 287.0)],
        );
        assert!(plan(&[&edge], &cut(true), &a4(true)).is_ok());
        // And without marks the same path is merely on the page.
        assert!(plan(&[&outside], &cut(false), &a4(true)).is_ok());
    }

    #[test]
    fn a_path_outside_the_page_is_refused_without_marks() {
        let off = path(PathRole::Cut, false, &[(-1.0, 20.0), (30.0, 20.0)]);
        assert_eq!(
            plan(&[&off], &cut(false), &a4(false)).unwrap_err(),
            JobRefusal::OutsidePage
        );
        let below = path(PathRole::Cut, false, &[(20.0, 20.0), (20.0, 298.0)]);
        assert_eq!(
            plan(&[&below], &cut(false), &a4(false)).unwrap_err(),
            JobRefusal::OutsidePage
        );
        // A4 is wider than the machine, so the far corner it can reach is 203 mm
        // across rather than the page's own 210.
        let edge = path(PathRole::Cut, false, &[(0.0, 0.0), (203.0, 297.0)]);
        let job = plan(&[&edge], &cut(false), &a4(false)).unwrap();
        assert_eq!(joined(&job), etx("M0,0·D5940,4060·"));
    }

    #[test]
    fn a_wide_page_is_refused_only_where_a_path_reaches_past_the_machine() {
        let wide = page_mm(300, 300, false);
        let near = path(PathRole::Cut, false, &[(20.0, 20.0), (203.0, 20.0)]);
        let job = plan(&[&near], &cut(false), &wide).unwrap();
        assert_eq!(
            job.setup_block(),
            etx("TG3·FN0·TB50,0·\\0,0·Z6000,4060·FX10,1·!5,1·FC18,1,1·FE0,1·")
        );
        let far = path(PathRole::Cut, false, &[(20.0, 20.0), (250.0, 20.0)]);
        assert_eq!(
            plan(&[&far], &cut(false), &wide).unwrap_err(),
            JobRefusal::PageTooWide("Portrait 3", 203.0)
        );
    }

    #[test]
    fn a_point_on_the_width_limit_never_passes_the_declared_width() {
        let line = path(PathRole::Cut, false, &[(10.0, 10.0), (203.025, 10.0)]);
        let job = plan(&[&line], &cut(false), &a4(false)).unwrap();
        let setup = String::from_utf8(job.setup_block()).unwrap();
        assert!(setup.contains("Z5940,4060"), "{setup}");
        assert_eq!(joined(&job), etx("M200,200·D200,4060·"));
    }

    #[test]
    fn exactly_the_point_limit_is_admitted() {
        // A zigzag of corner nodes two millimetres apart, so none merge.
        let zigzag = |n: usize| {
            let pts: Vec<(f32, f32)> = (0..n)
                .map(|i| (10.0 + (i % 2) as f32 * 2.0, 10.0 + (i / 2) as f32 * 0.1))
                .collect();
            path(PathRole::Cut, false, &pts)
        };
        let page = page_mm(100, 30000, false);
        let ok = zigzag(MAX_POINTS);
        let job = plan(&[&ok], &cut(false), &page).unwrap();
        assert_eq!(points(&joined(&job)).len(), MAX_POINTS);
        let over = zigzag(MAX_POINTS + 1);
        assert_eq!(
            plan(&[&over], &cut(false), &page).unwrap_err(),
            JobRefusal::TooManyPoints
        );
    }

    #[test]
    fn a_path_a_tenth_of_a_millimetre_outside_the_cut_area_is_refused() {
        let at = |x: f32| path(PathRole::Cut, false, &[(100.0, 100.0), (x, 100.0)]);
        let edge = at(200.0);
        assert!(plan(&[&edge], &cut(true), &a4(true)).is_ok());
        let past = at(200.1);
        assert_eq!(
            plan(&[&past], &cut(true), &a4(true)).unwrap_err(),
            JobRefusal::OutsideCutArea
        );
    }

    #[test]
    fn marks_asked_for_on_a_document_without_them_is_refused() {
        let sq = square(PathRole::Cut, 20.0, 30.0);
        assert_eq!(
            plan(&[&sq], &cut(true), &a4(false)).unwrap_err(),
            JobRefusal::NoMarks
        );
    }

    #[test]
    fn marks_too_far_apart_for_the_machine_are_refused_by_the_job() {
        // The page carries its marks whatever cutter it is going to. Whether
        // this one can find them 280 mm apart is asked here.
        let sq = square(PathRole::Cut, 20.0, 30.0);
        let wide = page_mm(300, 300, true);
        assert!(wide.marks.is_some());
        assert_eq!(
            plan(&[&sq], &cut(true), &wide).unwrap_err(),
            JobRefusal::PageTooWide("Portrait 3", 203.0)
        );
        // The same sheet goes to a machine that reaches across it.
        let cameo = Machine::find(crate::machine::VENDOR, 0x1137).unwrap();
        assert!(super::plan(&[&sq], &cut(true), &wide, cameo).is_ok());
        // Letter, which is why this moved: 195.9 mm between the marks, on a
        // Portrait.
        let mut doc = Document::new(2550, 3300).with_marks(true);
        doc.dpi = 300.0;
        let letter = Page::of(&doc);
        let sq = square(PathRole::Cut, 600.0, 900.0);
        assert!(plan(&[&sq], &cut(true), &letter).is_ok());
    }

    #[test]
    fn a_machine_with_no_mark_sensor_is_not_asked_to_find_marks() {
        let sd = Machine::ALL.iter().find(|m| !m.marks).unwrap();
        let sq = square(PathRole::Cut, 20.0, 30.0);
        assert_eq!(
            super::plan(&[&sq], &cut(true), &page_mm(180, 250, true), sd).unwrap_err(),
            JobRefusal::NoMarkSensor(sd.name)
        );
        assert!(super::plan(&[&sq], &cut(false), &page_mm(180, 250, true), sd).is_ok());
    }

    fn machine(product: u16) -> &'static Machine {
        Machine::find(crate::machine::VENDOR, product).unwrap()
    }

    #[test]
    fn the_portrait_4_is_told_its_own_mat_and_its_own_width() {
        // Letter on the 8.5 by 12 inch mat, 216 mm across.
        let sq = square(PathRole::Cut, 20.0, 30.0);
        let job = super::plan(
            &[&sq],
            &cut(false),
            &page_mm(216, 279, false),
            machine(0x113f),
        )
        .unwrap();
        assert_eq!(
            job.setup_block(),
            etx("TG11·FN0·TB50,0·\\0,0·Z5580,4320·FX10,1·!5,1·FC18,1,1·FE0,1·")
        );
        assert_eq!(job.area_block(), None);
    }

    #[test]
    fn a_cameo_4_selects_its_tool_and_takes_the_smallest_mat_that_holds_the_page() {
        let sq = square(PathRole::Cut, 20.0, 30.0);
        let depth = JobSettings {
            depth: Some(4),
            ..cut(false)
        };
        let job = super::plan(&[&sq], &depth, &a4(false), machine(0x1137)).unwrap();
        assert_eq!(
            job.setup_block(),
            etx("TG1·FN0·TB50,0·\\0,0·Z5940,4200·J1·FX10,1·!5,1·FC18,1,1·FE0,1·TF4,1·")
        );
        // A page longer than the square mat goes on the long one.
        let long = super::plan(
            &[&sq],
            &cut(false),
            &page_mm(210, 400, false),
            machine(0x1137),
        )
        .unwrap();
        assert!(long.setup_block().starts_with(&etx("TG2·")));
        // And with the mat switched off, none is declared.
        let bare = JobSettings {
            mat: false,
            ..cut(false)
        };
        let job = super::plan(&[&sq], &bare, &a4(false), machine(0x1137)).unwrap();
        assert!(job.setup_block().starts_with(&etx("TG0·")));
    }

    #[test]
    fn a_cameo_3_gets_its_own_order() {
        let sq = square(PathRole::Cut, 20.0, 30.0);
        let job = super::plan(&[&sq], &cut(false), &a4(false), machine(0x112f)).unwrap();
        assert_eq!(
            job.setup_block(),
            etx(
                "TG1·FN0·TB50,0·\\0,0·Z5940,4200·J1·!5,1·FX10,1·FE0,1·FF1,0,1·FF1,1,1·FC0,1,1·FC18,1,1·"
            )
        );
        let pen = JobSettings {
            use_marks: false,
            ..JobSettings::new(PathRole::Plot)
        };
        let sq = square(PathRole::Plot, 20.0, 30.0);
        let job = super::plan(&[&sq], &pen, &a4(false), machine(0x112f)).unwrap();
        let setup = String::from_utf8(job.setup_block()).unwrap();
        assert!(
            setup.ends_with("FC0,1,1\u{3}FE0,1\u{3}FF0,0,1\u{3}FF0,0,1\u{3}"),
            "{setup}"
        );
        assert_eq!(job.area_block(), None);
    }

    #[test]
    fn an_older_machine_gets_bare_commands_and_its_area_after_the_marks() {
        // A Cameo 2: no mat command, no tool number, and the cutting area is
        // sent once the marks have been found.
        let sq = square(PathRole::Cut, 20.0, 30.0);
        let job = super::plan(&[&sq], &cut(false), &a4(false), machine(0x112b)).unwrap();
        assert_eq!(
            job.setup_block(),
            etx("FW300·!5·FX10·FC18·FY1·FN0·TB50,0·FE0,0·")
        );
        assert_eq!(
            job.area_block(),
            Some(etx("\\0,0·Z5940,4200·L0·FE0,0·FF0,0,0·"))
        );
        // With marks the area is the span between them.
        let job = super::plan(&[&sq], &cut(true), &a4(true), machine(0x112b)).unwrap();
        assert_eq!(
            job.area_block(),
            Some(etx("\\0,0·Z5540,3800·L0·FE0,0·FF0,0,0·"))
        );
        // A pen.
        let sq = square(PathRole::Plot, 20.0, 30.0);
        let job = super::plan(
            &[&sq],
            &JobSettings {
                use_marks: false,
                ..JobSettings::new(PathRole::Plot)
            },
            &a4(false),
            machine(0x112b),
        )
        .unwrap();
        let setup = String::from_utf8(job.setup_block()).unwrap();
        assert!(setup.contains("\u{3}FC0\u{3}FY1\u{3}"), "{setup}");
    }

    #[test]
    fn a_blade_depth_goes_only_to_a_machine_that_sets_its_blade() {
        let sq = square(PathRole::Cut, 20.0, 30.0);
        let depth = JobSettings {
            depth: Some(6),
            ..cut(false)
        };
        // The Portrait 2 selects its tool first.
        let job = super::plan(&[&sq], &depth, &page_mm(200, 280, false), machine(0x1132)).unwrap();
        assert_eq!(
            job.setup_block(),
            etx("FW300·!5·FX10·FC18·J1·TF6,1·FY1·FN0·TB50,0·FE0,0·")
        );
        // The first Portrait has no AutoBlade and is sent no depth.
        let job = super::plan(&[&sq], &depth, &page_mm(200, 280, false), machine(0x1123)).unwrap();
        assert_eq!(
            job.setup_block(),
            etx("FW300·!5·FX10·FC18·FY1·FN0·TB50,0·FE0,0·")
        );
    }

    #[test]
    fn the_machine_is_told_the_marks_that_were_printed() {
        let sq = square(PathRole::Cut, 40.0, 50.0);
        let job = plan(&[&sq], &cut(true), &a4(true)).unwrap();
        assert_eq!(
            job.marks_block().unwrap(),
            etx("TB99·TB52,2·TB51,400·TB53,10·TB55,1·TB123,5540,3800,0,0·")
        );
        // Eight millimetre marks, drawn a millimetre thick.
        let mut doc = Document::new(210, 297).with_marks(true);
        doc.dpi = 25.4;
        doc.mark_mm = 8.0;
        let job = plan(&[&sq], &cut(true), &Page::of(&doc)).unwrap();
        assert_eq!(
            job.marks_block().unwrap(),
            etx("TB99·TB52,2·TB51,160·TB53,20·TB55,1·TB123,5540,3800,0,0·")
        );
    }

    #[test]
    fn a_lean_moves_a_cut_further_the_further_down_it_is() {
        // Down the sheet from the top mark: 0, 100 and 200 mm below it.
        let line = path(
            PathRole::Cut,
            false,
            &[(50.0, 10.0), (50.0, 110.0), (50.0, 210.0)],
        );
        let plain = plan(&[&line], &cut(true), &a4(true)).unwrap();
        assert_eq!(joined(&plain), etx("M0,800·D2000,800·D4000,800·"));
        // One millimetre left for every 100 mm down: twenty units, then forty.
        let leant = JobSettings {
            lean: -10,
            ..cut(true)
        };
        let job = plan(&[&line], &leant, &a4(true)).unwrap();
        assert_eq!(joined(&job), etx("M0,800·D2000,780·D4000,760·"));
        assert_eq!(job.setup_block(), plain.setup_block());
        assert_eq!(job.marks_block(), plain.marks_block());
        // It adds to the nudge and the top row moves by the nudge alone.
        let both = JobSettings {
            lean: 10,
            nudge: (5, 0),
            ..cut(true)
        };
        let job = plan(&[&line], &both, &a4(true)).unwrap();
        assert_eq!(joined(&job), etx("M0,810·D2000,830·D4000,850·"));
        // Past its bound it is read at the bound, and a point it carries out
        // of the area refuses the job as a nudge does.
        let far = JobSettings {
            lean: i16::MAX,
            ..cut(true)
        };
        assert_eq!(far.clamped(&Machine::PORTRAIT_3).lean, MAX_LEAN);
        let edge = path(PathRole::Cut, false, &[(10.0, 10.0), (10.0, 200.0)]);
        let left = JobSettings {
            lean: -10,
            ..cut(true)
        };
        assert_eq!(
            plan(&[&edge], &left, &a4(true)).err(),
            Some(JobRefusal::MovedOutside)
        );
    }

    #[test]
    fn a_nudge_moves_every_point_and_nothing_else() {
        let line = path(PathRole::Cut, false, &[(50.0, 60.0), (70.0, 60.0)]);
        let plain = plan(&[&line], &cut(true), &a4(true)).unwrap();
        assert_eq!(joined(&plain), etx("M1000,800·D1000,1200·"));
        // 1.5 mm left and 0.5 mm down: thirty units and ten.
        let moved = JobSettings {
            nudge: (-15, 5),
            ..cut(true)
        };
        let job = plan(&[&line], &moved, &a4(true)).unwrap();
        assert_eq!(joined(&job), etx("M1010,770·D1010,1170·"));
        assert_eq!(job.setup_block(), plain.setup_block());
        assert_eq!(job.marks_block(), plain.marks_block());
        // Past its bound it is read at the bound: ten millimetres.
        let far = JobSettings {
            nudge: (i16::MAX, i16::MAX),
            ..cut(true)
        };
        let job = plan(&[&line], &far, &a4(true)).unwrap();
        assert_eq!(joined(&job), etx("M1200,1000·D1200,1400·"));
        // A path it would carry out of the area refuses the job. It is
        // never flattened against the edge, which is a shape cut wrong.
        let edge = path(PathRole::Cut, false, &[(10.0, 10.0), (200.0, 10.0)]);
        assert!(plan(&[&edge], &cut(true), &a4(true)).is_ok());
        for nudge in [(-1, 0), (0, -1), (100, 0)] {
            let moved = JobSettings { nudge, ..cut(true) };
            assert_eq!(
                plan(&[&edge], &moved, &a4(true)).err(),
                Some(JobRefusal::MovedOutside),
                "{nudge:?}"
            );
        }
    }

    #[test]
    fn force_and_speed_are_clamped_to_the_machine() {
        let sq = square(PathRole::Cut, 20.0, 30.0);
        let high = JobSettings {
            pressure: 200,
            speed: 99,
            ..cut(false)
        };
        let alpha = Machine::find(crate::machine::VENDOR_ALPHA, 0x0001).unwrap();
        let setup = |m: &Machine| {
            String::from_utf8(
                super::plan(&[&sq], &high, &page_mm(180, 250, false), m)
                    .unwrap()
                    .setup_block(),
            )
            .unwrap()
        };
        // An Alpha stops at 33 too: see its row.
        assert!(setup(alpha).contains("FX33,1\u{3}!30,1\u{3}"));
        assert!(setup(machine(0x1137)).contains("FX33,1\u{3}!30,1\u{3}"));
        assert!(setup(machine(0x112f)).contains("!10,1\u{3}FX33,1\u{3}"));
        assert!(setup(machine(0x112b)).contains("!10\u{3}FX33\u{3}"));
    }

    #[test]
    fn no_paths_of_the_role_is_refused() {
        assert_eq!(
            plan(&[], &cut(true), &a4(true)).unwrap_err(),
            JobRefusal::NoPaths(PathRole::Cut)
        );
        let plotted = square(PathRole::Plot, 20.0, 30.0);
        assert_eq!(
            plan(&[&plotted], &cut(true), &a4(true)).unwrap_err(),
            JobRefusal::NoPaths(PathRole::Cut)
        );
        let cutting = square(PathRole::Cut, 20.0, 30.0);
        assert_eq!(
            plan(&[&cutting], &JobSettings::new(PathRole::Plot), &a4(true)).unwrap_err(),
            JobRefusal::NoPaths(PathRole::Plot)
        );
        let ink = square(PathRole::Ink, 20.0, 30.0);
        assert_eq!(
            plan(&[&ink], &JobSettings::new(PathRole::Ink), &a4(true)).unwrap_err(),
            JobRefusal::InkRole
        );
    }

    #[test]
    fn a_degenerate_path_is_dropped_and_alone_refuses() {
        let speck = path(
            PathRole::Cut,
            true,
            &[(20.0, 20.0), (20.01, 20.0), (20.01, 20.01)],
        );
        let lone = path(PathRole::Cut, false, &[(20.0, 20.0)]);
        assert_eq!(
            plan(&[&speck, &lone], &cut(true), &a4(true)).unwrap_err(),
            JobRefusal::NoPaths(PathRole::Cut)
        );
        let sq = square(PathRole::Cut, 20.0, 30.0);
        let job = plan(&[&speck, &sq, &lone], &cut(true), &a4(true)).unwrap();
        assert_eq!(job.path_count(), 1);
        assert_eq!(
            joined(&job),
            etx("M200,200·D200,400·D400,400·D400,200·D200,200·")
        );
    }

    #[test]
    fn consecutive_points_in_one_machine_unit_are_merged() {
        let p = path(
            PathRole::Cut,
            false,
            &[(10.0, 30.0), (10.01, 30.0), (50.0, 30.0), (50.0, 30.02)],
        );
        let job = plan(&[&p], &cut(false), &a4(false)).unwrap();
        assert_eq!(joined(&job), etx("M600,200·D600,1000·"));
    }

    #[test]
    fn too_many_points_is_refused() {
        let pts: Vec<(f32, f32)> = (0..=MAX_POINTS)
            .map(|i| (20.0 + (i % 2) as f32, 20.0 + (i % 100) as f32))
            .collect();
        let many = path(PathRole::Cut, false, &pts);
        assert_eq!(
            plan(&[&many], &cut(true), &a4(true)).unwrap_err(),
            JobRefusal::TooManyPoints
        );
        // Passes count, because every one of them is sent.
        let half: Vec<(f32, f32)> = pts[..MAX_POINTS / 2 + 1].to_vec();
        let half = path(PathRole::Cut, false, &half);
        assert!(plan(&[&half], &cut(true), &a4(true)).is_ok());
        let twice = JobSettings {
            passes: 2,
            ..cut(true)
        };
        assert_eq!(
            plan(&[&half], &twice, &a4(true)).unwrap_err(),
            JobRefusal::TooManyPoints
        );
    }

    #[test]
    fn settings_are_clamped_into_what_the_machine_takes() {
        let line = path(PathRole::Cut, false, &[(10.0, 30.0), (50.0, 30.0)]);
        let low = JobSettings {
            pressure: 0,
            speed: 0,
            passes: 0,
            ..cut(false)
        };
        let job = plan(&[&line], &low, &a4(false)).unwrap();
        assert_eq!(
            job.setup_block(),
            etx("TG3·FN0·TB50,0·\\0,0·Z5940,4060·FX1,1·!1,1·FC18,1,1·FE0,1·")
        );
        assert_eq!(joined(&job), etx("M600,200·D600,1000·"));
        let high = JobSettings {
            pressure: 200,
            speed: 99,
            passes: 9,
            ..cut(false)
        };
        let job = plan(&[&line], &high, &a4(false)).unwrap();
        assert_eq!(
            job.setup_block(),
            etx("TG3·FN0·TB50,0·\\0,0·Z5940,4060·FX33,1·!30,1·FC18,1,1·FE0,1·")
        );
        assert_eq!(joined(&job), etx(&"M600,200·D600,1000·".repeat(5)));
    }

    #[test]
    fn the_defaults_are_these() {
        let c = JobSettings::new(PathRole::Cut);
        assert_eq!(
            (c.use_marks, c.pressure, c.speed, c.passes),
            (true, 10, 5, 1)
        );
        for role in PathRole::ALL {
            assert_eq!(JobSettings::new(role).depth, None, "{role:?}");
        }
        let p = JobSettings::new(PathRole::Plot);
        assert_eq!(
            (p.use_marks, p.pressure, p.speed, p.passes),
            (true, 5, 8, 1)
        );
        let i = JobSettings::new(PathRole::Ink);
        assert_eq!(
            (i.use_marks, i.pressure, i.speed, i.passes),
            (true, 5, 8, 1)
        );
    }

    #[test]
    fn every_refusal_has_its_own_sentence() {
        // Exhaustive by position: a new variant fails to compile here until it
        // is given a place in `all`.
        fn place(r: &JobRefusal) -> usize {
            match r {
                JobRefusal::NoPaths(role) => match role {
                    PathRole::Cut => 0,
                    PathRole::Plot => 1,
                    PathRole::Ink => 2,
                },
                JobRefusal::InkRole => 3,
                JobRefusal::OutsideCutArea => 4,
                JobRefusal::OutsidePage => 5,
                JobRefusal::PageTooWide(..) => 6,
                JobRefusal::NoMarkSensor(_) => 7,
                JobRefusal::NoMarks => 8,
                JobRefusal::MovedOutside => 9,
                JobRefusal::TooManyPoints => 10,
            }
        }
        let all = [
            JobRefusal::NoPaths(PathRole::Cut),
            JobRefusal::NoPaths(PathRole::Plot),
            JobRefusal::NoPaths(PathRole::Ink),
            JobRefusal::InkRole,
            JobRefusal::OutsideCutArea,
            JobRefusal::OutsidePage,
            JobRefusal::PageTooWide("Portrait 3", 203.0),
            JobRefusal::NoMarkSensor("Silhouette SD"),
            JobRefusal::NoMarks,
            JobRefusal::MovedOutside,
            JobRefusal::TooManyPoints,
        ];
        let mut seen = std::collections::HashSet::new();
        for (i, r) in all.iter().enumerate() {
            assert_eq!(place(r), i);
            let s = r.sentence();
            assert!(!s.is_empty(), "{r:?}");
            assert!(!s.contains('\u{2014}') && !s.contains('\u{2013}'), "{s}");
            assert!(s.is_ascii(), "{s}");
            assert!(seen.insert(s.clone()), "{r:?} repeats {s}");
        }
    }

    #[test]
    fn paths_of_skips_hidden_layers_and_the_other_role() {
        let mut stack = LayerStack::new();
        let a = square(PathRole::Cut, 20.0, 30.0);
        let b = square(PathRole::Plot, 20.0, 30.0);
        let c = square(PathRole::Cut, 40.0, 50.0);
        let d = square(PathRole::Cut, 60.0, 70.0);
        let ink = square(PathRole::Ink, 80.0, 90.0);
        stack
            .add_vector_layer("one", VectorObject::Paths(vec![a.clone(), b.clone(), ink]))
            .unwrap();
        let hidden = stack
            .add_vector_layer("two", VectorObject::Paths(vec![d.clone()]))
            .unwrap();
        stack
            .add_vector_layer("three", VectorObject::Paths(vec![c.clone()]))
            .unwrap();
        stack.get_mut(hidden).unwrap().visible = false;
        assert_eq!(paths_of(&stack, PathRole::Cut), vec![&a, &c]);
        assert_eq!(paths_of(&stack, PathRole::Plot), vec![&b]);
        assert!(paths_of(&stack, PathRole::Ink).is_empty());
    }

    #[test]
    fn paths_inside_a_hidden_folder_are_not_returned() {
        let mut stack = LayerStack::new();
        let a = square(PathRole::Cut, 20.0, 30.0);
        let inside = square(PathRole::Cut, 40.0, 50.0);
        stack
            .add_vector_layer("shown", VectorObject::Paths(vec![a.clone()]))
            .unwrap();
        let kept = stack
            .add_vector_layer("kept", VectorObject::Paths(vec![inside.clone()]))
            .unwrap();
        assert_eq!(paths_of(&stack, PathRole::Cut), vec![&a, &inside]);
        let folder = stack.group(&[kept]).unwrap();
        // The layer's own eye stays on; only the folder's goes off.
        stack.get_mut(folder).unwrap().visible = false;
        assert!(stack.get_mut(kept).unwrap().visible);
        assert_eq!(paths_of(&stack, PathRole::Cut), vec![&a]);
    }

    #[test]
    fn a_page_is_measured_from_its_document() {
        let page = a4(true);
        assert_eq!(page.size_mm, Vec2::new(210.0, 297.0));
        assert_eq!(page.mm_per_pixel, 1.0);
        assert_eq!(page.marks.unwrap().span, Vec2::new(190.0, 277.0));
        assert!(a4(false).marks.is_none());
    }
}
