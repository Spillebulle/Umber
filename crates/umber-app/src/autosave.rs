//! Writing open documents out on a timer, without the painter noticing.
//!
//! Umber's Save is an explicit act: it blocks on a GPU readback once per layer,
//! encodes eight PNGs, and writes an archive. Doing that on a five-minute timer
//! would stop the canvas dead in the middle of a stroke, which is the one thing
//! this application exists not to do. So an autosave is the same file written
//! by an entirely different route:
//!
//! 1. **It starts only at a quiet moment.** [`Autosave::next_due`] refuses
//!    while the pointer is down or a stroke is live, so "every five minutes"
//!    is really "at the first quiet moment after five minutes". That is what a
//!    painter wants anyway — nobody wants their work written down halfway
//!    through a line.
//! 2. **The pixels come off the GPU without a stall**, through
//!    `CanvasRenderer::begin_capture`: one layer in flight at a time, read back
//!    four megabytes per frame, collected by a poll that never waits. Measured
//!    on a 2048-square eight-layer document, the worst frame it adds is about a
//!    millisecond.
//! 3. **The encode and the writing happen on a thread, one slice at a time.**
//!    Deflating eight canvas-sized PNGs is seconds of CPU; none of it belongs
//!    on the frame loop. The writer here is the same shape as the one in
//!    [`crate::prefs`], with one difference that is the whole of
//!    `docs/perf/formats-and-host-memory.md` §10.1: each slice is sent to it as
//!    it comes home rather than the document being handed over whole, so the
//!    canvas-sized buffer is encoded and dropped instead of waiting for the
//!    rest of the stack. Twenty-four slices at 400 MB were resident at once
//!    before the writer had started; what stands now is the PNG the archive was
//!    going to hold anyway, plus the flattened preview.
//!
//! # Where it writes
//!
//! * A document that has **never been saved** goes to the internal location
//!   only — [`internal_dir`], under the platform's *data* directory beside the
//!   brush library. There is nowhere else it could go: Umber has not been told
//!   where the painter wants it, and inventing a location in their documents
//!   folder would be putting files somewhere they did not ask for.
//! * A document that **has a path** is written to both. Writing its own file is
//!   the point of an autosave, and the internal copy is what survives the file
//!   being overwritten by something else, or a drive going away.
//!
//! One archive still reaches both, and it is no longer one `Vec<u8>` doing it.
//! `docformat::save_from` *streams* the archive into the internal copy as it is
//! built — the whole thing in memory was every layer's PNG at once plus the
//! doubling a growing `Vec` pays, which on the documents
//! `docs/perf/formats-and-host-memory.md` argues from is gigabytes every five
//! minutes — and the painter's own file is a copy of that finished file, made
//! through the same `docformat::write_with` so there is still exactly one
//! temp-and-rename. Where the internal copy could not be written there is
//! nothing to copy from, so the document is encoded a second time straight into
//! the painter's file; that is only possible because [`CaptureSource`] borrows
//! what it serves rather than consuming it, which survived the move to encoded
//! slices — two passes over a `LayerImage` are two writes of the same bytes.
//!
//! Autosaving to the document's own path **overwrites it without asking**. That
//! is deliberate and it is what was asked for; it is also why the tab's dot is
//! cleared when — and only when — the document has not moved since the capture
//! began. See [`crate::session::Session::mark_autosaved`].
//!
//! # What it does not write
//!
//! The undo history. A save carries it when the preference is on, and the file
//! format has room for it, but the history is up to 32 MB of PNG-encoded
//! patches and re-encoding all of it every five minutes, unattended, is a cost
//! nobody asked for. An autosave is a recovery artefact: it exists so that the
//! painting is not lost, not so that the afternoon can be replayed.
//!
//! # Expiry
//!
//! Internal copies are deleted once they are older than the configured age.
//! **[`Reaper`] is the only thing in Umber that deletes a document, and it can
//! only reach inside one directory.** See its own documentation — that
//! containment is structural, not a matter of the callers being careful.
//!
//! # Offering a copy back
//!
//! Writing copies is only half of a recovery. The other half is that the next
//! start of Umber *offers* them, and that needs one fact the copies themselves
//! cannot carry: did the last session end on purpose, or did it stop?
//!
//! [`SessionMark`] is the answer. One small file per run, under
//! [`SESSIONS_DIR`], **held open and exclusively locked for the whole run**:
//!
//! * A **clean exit** removes it — [`Autosave::end_run`], from the one place
//!   the event loop is known to have finished.
//! * A **crash, a hard kill, an out-of-memory or a power cut** leaves it. That
//!   is the whole point: a crash report is written by a panic hook and proves a
//!   panic, but nothing is written when the process is killed outright, so a
//!   report on disk cannot be the only signal.
//! * **A second copy of Umber running** holds its own marker, locked, and the
//!   first one's marker is locked too — so neither mistakes the other for a
//!   session that died. The lock is the operating system's, which is exactly
//!   why it survives every way a process can stop without warning; a recorded
//!   process id would not, because ids are reused.
//! * A lock that can be neither taken nor refused — a file system that does not
//!   support locking — is read as **still running**. Not offering costs an
//!   offer, which the autosave folder still holds; over-offering would put two
//!   processes on one painting.
//!
//! The marker also carries what the session had open, refreshed by
//! [`Autosave::note_documents`] on the same terms
//! [`crate::crash::note_documents`] keeps: called every frame, reduced to one
//! number first, and rebuilt only when that number moves. That is what lets a
//! document closed or saved after its copy was written stop being offered.

use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant, SystemTime};

use glam::UVec2;
use serde::{Deserialize, Serialize};
use umber_core::docformat::{self, Canvas, SaveDocument, SaveLayer};
use umber_core::textobj::TextObject;
use umber_core::{Background, BlendMode, Effect};
use umber_render::{CanvasRenderer, DocumentCapture, Gpu};

use crate::editor::Editor;
use crate::session::{DocId, Session};
use crate::tabs::Notice;

/// Directory under the platform data directory that holds the internal copies.
pub const DIR_NAME: &str = "autosave";

/// Directory under [`DIR_NAME`] that holds one [`SessionMark`] per run.
///
/// A subdirectory rather than a name beside the copies, so [`Reaper`] — which
/// does not recurse and only ever considers a `.ora` — cannot see a marker at
/// all, and so the folder somebody opens from Settings holds their documents
/// and one folder of Umber's bookkeeping rather than the two mixed together.
pub const SESSIONS_DIR: &str = "sessions";

/// How often an autosave runs out of the box.
pub const DEFAULT_INTERVAL_MINUTES: u32 = 5;

/// Bounds on the interval, matching the slider in the settings dialog. Below a
/// minute the capture of a large document would barely finish before the next
/// began; above two hours it is not an autosave.
pub const MIN_INTERVAL_MINUTES: u32 = 1;
pub const MAX_INTERVAL_MINUTES: u32 = 120;

/// How long an internal copy is kept, out of the box: thirty days.
pub const DEFAULT_EXPIRY_HOURS: u32 = 30 * 24;

/// Longest expiry the settings dialog offers, and the ceiling a hand-edited
/// preferences file is clamped to: a year.
pub const MAX_EXPIRY_HOURS: u32 = 24 * 365;

/// The ladder the settings dialog's expiry control steps through, in hours.
///
/// Zero is "keep for ever". A ladder rather than a free slider because the
/// useful answers are a handful of round durations and nobody wants to land
/// exactly on 720 by dragging; the preferences file still takes any number of
/// hours, so a hand-edited 100 survives until the control is next touched.
pub const EXPIRY_LADDER: [u32; 8] = [0, 6, 24, 72, 168, 336, DEFAULT_EXPIRY_HOURS, 2160];

// ---------------------------------------------------------------------------
// Where the internal copies live
// ---------------------------------------------------------------------------

/// The internal autosave directory, or `None` on a system with no home
/// directory — a real case in containers and on some CI runners.
///
/// The **data** directory, not the configuration one: these are documents, and
/// a config directory is for settings. It sits beside the brush library, which
/// [`umber_core::preset::UserLibrary::default_dir`] finds the same way.
pub fn internal_dir() -> Option<PathBuf> {
    directories::ProjectDirs::from("", "", "Umber").map(|d| d.data_dir().join(DIR_NAME))
}

/// Where one run's [`SessionMark`] goes. Inside [`internal_dir`], so there is
/// still only one statement of where Umber keeps its own copies.
pub fn sessions_dir() -> Option<PathBuf> {
    internal_dir().map(|d| d.join(SESSIONS_DIR))
}

/// The path as the settings dialog shows it, or a plain explanation when there
/// is none. Never a silent blank.
pub fn internal_dir_label() -> String {
    match internal_dir() {
        // A path nobody can go to says nothing.
        Some(_) if !CAN_REVEAL => "Umber's own storage".to_string(),
        Some(path) => path.display().to_string(),
        None => "unavailable: this system has no data directory".to_string(),
    }
}

/// Whether there is a file manager that could be shown one of Umber's own
/// folders. Android keeps an application's storage to itself, so a button there
/// could only fail.
pub const CAN_REVEAL: bool = cfg!(not(target_os = "android"));

/// Show a directory in the system file manager.
///
/// Best effort by construction: there is no portable way to ask, and a desktop
/// with no file manager is a real configuration. A failure is logged and
/// nothing else happens, because the settings dialog already prints the path
/// beside the button.
///
/// Not offered at all where [`CAN_REVEAL`] is false.
pub fn reveal(path: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(path)?;
    let command = if cfg!(target_os = "windows") {
        "explorer"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    // Explorer reports failure with a non-zero exit code even when it worked,
    // so the status is deliberately not checked on any platform — spawning is
    // the whole of what can be known here.
    std::process::Command::new(command).arg(path).spawn()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Expiry
// ---------------------------------------------------------------------------

/// Why a deleter would not delete something.
///
/// One vocabulary shared by the two — [`Reaper`] and [`Marks`] — rather than
/// one each, and each of them can only produce a subset of it: a reaper never
/// answers [`Refused::NotASessionMark`] and a marks deleter never answers
/// [`Refused::NotAnAutosave`]. That is the point rather than an untidiness.
/// Both refusals mean the same thing — *this is not the kind of file I delete*
/// — and the two are kept apart precisely so each can only say it about its
/// own kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    /// It does not resolve to a file directly inside the reaper's root.
    Outside,
    /// Not a plain file — a directory, or a symbolic link.
    NotAPlainFile,
    /// Not a name an autosave writes.
    NotAnAutosave,
    /// Not a name [`SessionMark`] writes. Only [`Marks`] can answer this, and
    /// only [`Marks`] can act on it — see its own documentation for why the two
    /// deleters are kept apart.
    NotASessionMark,
    /// The file system said no.
    Io(String),
}

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Outside => write!(f, "it is not inside the autosave folder"),
            Self::NotAPlainFile => write!(f, "it is not a plain file"),
            Self::NotAnAutosave => write!(f, "it is not an autosave"),
            Self::NotASessionMark => write!(f, "it is not a session marker"),
            Self::Io(e) => write!(f, "{e}"),
        }
    }
}

/// What one sweep did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Expired {
    pub deleted: usize,
    /// Everything the reaper looked at and would not touch, with the reason.
    /// Kept rather than counted so a refusal can be logged with its path.
    pub refused: Vec<(PathBuf, Refused)>,
}

/// The one thing in Umber that deletes a document — and it can only reach
/// inside a single directory.
///
/// **Expiry must never touch a file the painter chose the location of.**
/// Deleting somebody's painting is the worst thing this application could do,
/// and "the callers only ever hand it internal paths" is not good enough: a
/// later change makes that false, silently, and nobody finds out until an
/// afternoon has gone. So the containment is in the type rather than in the
/// callers.
///
/// A `Reaper` is built around one **canonicalised** root and refuses anything
/// that does not resolve to a file *directly inside* it:
///
/// * The root is resolved once, at construction. A relative path, a `..`, a
///   junction or a symbolic link in it is gone by the time anything is
///   compared against it.
/// * Every candidate is resolved independently before it is compared, so a
///   symbolic link inside the directory pointing at `~/paintings/hands.ora`
///   resolves *outside* the root and is refused. The metadata is read with
///   `symlink_metadata`, which does not follow, so a link is refused as "not a
///   plain file" before it is even resolved.
/// * The comparison is *parent equals root*, not "starts with", so the reaper
///   cannot descend. It never recurses either.
/// * Only names an autosave writes are candidates: a `.ora`, or one of the
///   `.ora.saving-<pid>-<n>` temporaries a write that died halfway leaves
///   behind. That is now the *only* thing that clears one — the name is unique
///   per writer, so the next save no longer overwrites it. See
///   [`is_autosave_name`].
///
/// `a_reaper_refuses_a_path_outside_its_root` and
/// `a_documents_own_file_survives_its_internal_copy_expiring` pin the two that
/// matter.
#[derive(Clone, Debug)]
pub struct Reaper {
    root: PathBuf,
}

impl Reaper {
    /// Build a reaper for `root`, resolving it once and for all.
    ///
    /// Fails when the directory does not exist, which is the ordinary state
    /// before the first autosave and means there is nothing to expire.
    pub fn new(root: &Path) -> std::io::Result<Self> {
        Ok(Self {
            root: std::fs::canonicalize(root)?,
        })
    }

    /// Delete every internal autosave last written more than `max_age` ago.
    ///
    /// Age comes from the file system's modification time rather than from
    /// anything encoded in the name: a name is something anyone can write, and
    /// "when was this last autosaved" is exactly what an mtime means.
    ///
    /// A file dated in the *future* — a clock that has been put back, a copy
    /// restored from a backup — is left alone rather than treated as infinitely
    /// old. Leaning towards keeping is the only defensible direction here.
    pub fn expire(&self, max_age: Duration, now: SystemTime) -> Expired {
        let mut out = Expired::default();
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return out;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            // Does not follow links, so a link's own metadata is what is read.
            let Ok(meta) = std::fs::symlink_metadata(&path) else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let Ok(modified) = meta.modified() else {
                continue;
            };
            let Ok(age) = now.duration_since(modified) else {
                continue;
            };
            if age <= max_age {
                continue;
            }
            match self.remove(&path) {
                Ok(()) => out.deleted += 1,
                Err(why) => out.refused.push((path, why)),
            }
        }
        out
    }

    /// Delete one file, refusing anything that is not an autosave of this
    /// reaper's own directory.
    ///
    /// Public, and the only way out of this module to a `remove_file`, so that
    /// every deletion goes through the checks above rather than around them.
    pub fn remove(&self, candidate: &Path) -> Result<(), Refused> {
        // Before anything else, and without following: a symbolic link is
        // never something Umber wrote, and following one is precisely how a
        // reaper reaches a file the painter chose the location of.
        let meta = std::fs::symlink_metadata(candidate).map_err(|e| Refused::Io(e.to_string()))?;
        if !meta.is_file() {
            return Err(Refused::NotAPlainFile);
        }
        if !is_autosave_name(candidate) {
            return Err(Refused::NotAnAutosave);
        }
        // Resolved, so `..`, a junction, or a link anywhere along the path
        // cannot walk out of the root behind the comparison's back.
        let resolved = std::fs::canonicalize(candidate).map_err(|e| Refused::Io(e.to_string()))?;
        if resolved.parent() != Some(self.root.as_path()) {
            return Err(Refused::Outside);
        }
        std::fs::remove_file(&resolved).map_err(|e| Refused::Io(e.to_string()))
    }
}

/// True for the two names an autosave writes: the archive, and the temporary
/// neighbour `docformat::write_with` renames into place.
///
/// **The temporary is `<name>.ora.saving-<pid>-<n>` and not `<name>.ora.saving`**,
/// so this matches on the prefix of the tail rather than on the whole of it.
/// `write_with` made the name unique because two writers of one document
/// sharing it truncate each other's work; the price is that a temporary a hard
/// kill leaves behind is no longer overwritten by the next save, which makes
/// *this* the thing that clears it up. Matching only the old exact spelling
/// would have left every such file in the autosave directory for ever.
fn is_autosave_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    let ext = format!(".{}", docformat::EXTENSION);
    if lower.ends_with(&ext) {
        return true;
    }
    // The temporary, in both spellings it has had. What follows `.ora.saving`
    // has to be nothing or `write_with`'s `-<pid>-<n>`, rather than merely
    // *containing* the phrase: this decides what `Reaper` deletes, and a
    // `notes.ora.saving.bak` somebody dropped in the folder is not Umber's to
    // remove. `rsplit_once` so the tail is what follows the last occurrence.
    match lower.rsplit_once(format!("{ext}.saving").as_str()) {
        Some((_, tail)) => {
            tail.is_empty()
                || (tail.starts_with('-')
                    && tail.len() > 1
                    && tail[1..].bytes().all(|b| b.is_ascii_digit() || b == b'-'))
        }
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Naming
// ---------------------------------------------------------------------------

/// FNV-1a, written out rather than taken from `DefaultHasher`.
///
/// The internal copy's name has to be the *same* one next week, so a document
/// autosaved today is overwritten rather than accumulated. `DefaultHasher` is
/// explicitly not stable between Rust releases, so an upgrade would silently
/// rename every internal copy and leave the old ones to expire — a directory
/// slowly filling with duplicates of the same painting.
fn digest(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

/// A file name stem taken from a title, safe on every platform.
fn stem_of(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' || c == ' ' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('-').trim();
    let short: String = trimmed.chars().take(48).collect();
    if short.is_empty() {
        "untitled".to_string()
    } else {
        short.trim_end().to_string()
    }
}

/// The name of one document's internal copy.
///
/// A document with a path is keyed on that path, so reopening it tomorrow
/// autosaves over yesterday's copy rather than beside it. One that has never
/// been saved is keyed on this run and its own number, because two untitled
/// documents in one session are two paintings — and an untitled document today
/// is not the untitled document of a week ago either.
fn internal_name(stem: &str, key: u64) -> String {
    format!("{stem}-{key:016x}.{}", docformat::EXTENSION)
}

// ---------------------------------------------------------------------------
// Did the last session end cleanly?
// ---------------------------------------------------------------------------

/// The shape of a marker file. Bumped only if a field's *meaning* changes;
/// adding one does not need it, because every field is `#[serde(default)]`.
///
/// A marker this build cannot read is **discarded**, not refused: it names
/// copies that are still on disk either way, and the folder is one click away
/// in Settings. Same rule the undo history's manifest lives by.
const MARK_FORMAT: u32 = 1;

/// How much newer the painter's own file has to be before it counts as newer
/// than the internal copy.
///
/// Two seconds because an autosave writes the internal copy and then the
/// document's own file, a moment apart, and because FAT records a modification
/// time to the nearest two seconds. Without the slack the two halves of one
/// autosave read as "the copy is behind" on a memory stick.
const SAME_MOMENT: Duration = Duration::from_secs(2);

/// How much of a document's title the marker keeps.
///
/// Far beyond any real title — a file name is bounded by the file system long
/// before this — and here for the reason [`crate::crash::Report`] bounds every
/// field it writes: an unbounded write from a path that runs unattended is the
/// shape of failure both of these exist to avoid.
const TITLE_LIMIT: usize = 200;

/// One document, as the running session last described it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkedDocument {
    #[serde(default)]
    pub title: String,
    /// The file the painter chose, if the document had one. A `String` rather
    /// than a `PathBuf` for the reason [`crate::crash::Report`]'s is: this goes
    /// through JSON, and a path that is not UTF-8 must not fail the write — a
    /// marker that refused to be written is a recovery nobody is offered.
    ///
    /// The trade is that such a path comes back with replacement characters in
    /// it. The ceiling on that is low and worth stating: a mangled name cannot
    /// collide with a real one, so a Save through it creates an oddly named
    /// file rather than overwriting the wrong painting.
    #[serde(default)]
    pub path: Option<String>,
    /// The internal copy chosen for this document, if one has been.
    ///
    /// Chosen when a capture *begins*, so the file it names may not exist —
    /// [`offer_from`] reads the file system rather than trusting this, and
    /// [`ours`] refuses anything that is not a copy of Umber's own.
    ///
    /// Lossy for the same reason [`MarkedDocument::path`] is, and the failure
    /// is the safe direction: a mangled name does not exist, so the document is
    /// listed as one there is no copy of rather than opened from the wrong
    /// file.
    #[serde(default)]
    pub copy: Option<String>,
    /// Whether closing this document would have lost something, as of the last
    /// time the marker was written. Exactly [`crate::session::Tab::modified`].
    #[serde(default)]
    pub modified: bool,
}

/// What one run of Umber leaves behind while it is running.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    #[serde(default)]
    pub format: u32,
    /// The Umber that was running.
    ///
    /// Written, and read by nothing — deliberately, and unlike
    /// [`SessionRecord::format`], which is compared. What it is for is the
    /// person looking at the file: a marker that outlives its build is one
    /// somebody is debugging, and "which Umber left this" is the first thing
    /// they will want. [`MARK_FORMAT`] is what decides whether the file may be
    /// acted on.
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub documents: Vec<MarkedDocument>,
}

/// This run's marker: a file that exists for exactly as long as Umber is
/// running, and is **locked** for exactly as long as this process holds it.
///
/// The lock is what makes the whole scheme work, and it is not a detail:
///
/// * It is released by the operating system when the process ends, **however**
///   it ends. A hard kill, an out-of-memory, a power cut and an ordinary panic
///   all leave the file behind with nobody holding it, which is precisely the
///   reading "this session did not end cleanly".
/// * It cannot go stale. A recorded process id can — ids are reused, and a
///   marker naming one would eventually point at somebody's web browser.
/// * A second Umber sees the first's marker *locked* and leaves it alone, so
///   starting a second window does not offer to recover the documents open in
///   the first.
///
/// The record is rewritten in place through the same handle, so the lock is
/// never let go of in the middle of a run.
#[derive(Debug)]
pub struct SessionMark {
    path: PathBuf,
    file: std::fs::File,
}

impl SessionMark {
    /// Create this run's marker in `dir` and take its lock.
    ///
    /// The name is the run's own token, so two Umbers started in the same
    /// millisecond still get a file each — and if they somehow did not, the
    /// lock refuses the second rather than letting it overwrite the first.
    pub fn open(dir: &Path, token: u64) -> std::io::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join(mark_name(token));
        // **Not** `truncate`, and that is the one subtle thing here: the file is
        // opened before it is locked, so truncating on open would empty a
        // marker somebody else is holding *before* finding out they hold it —
        // wiping a running session's record on the way to failing. The record
        // is truncated by `write` instead, which only ever runs once the lock
        // is ours, and until then nothing may read the file because we hold it.
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)?;
        // Write access on both platforms: Windows' `LockFileEx` wants a handle
        // that can be written to, and this handle is the one the record is
        // rewritten through anyway.
        file.try_lock().map_err(|e| match e {
            std::fs::TryLockError::Error(e) => e,
            std::fs::TryLockError::WouldBlock => {
                std::io::Error::other("another Umber already holds this marker")
            }
        })?;
        Ok(Self { path, file })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Replace what the marker says. Truncate-and-write through the handle that
    /// holds the lock, so nothing has to be closed and reopened.
    pub fn write(&mut self, record: &SessionRecord) -> std::io::Result<()> {
        use std::io::{Seek, Write};
        let bytes = serde_json::to_vec(record).map_err(std::io::Error::other)?;
        self.file.set_len(0)?;
        self.file.rewind()?;
        self.file.write_all(&bytes)?;
        self.file.flush()
    }
}

/// The one thing that deletes a **session marker** — and it is deliberately not
/// [`Reaper`].
///
/// The temptation is to widen `Reaper` by one name. That is exactly the
/// loosening its own documentation refuses: it is the only thing in Umber that
/// may delete a *document*, and the narrowness of "a `.ora` directly inside one
/// canonicalised root" is what makes that safe to reason about. A second, much
/// smaller deleter that can only ever reach a sixteen-hex-digit `.json` inside
/// the `sessions` directory takes nothing away from that guarantee, where a
/// `Reaper` that had learnt about a second extension would.
///
/// The containment is the same shape, and for the same reasons: one
/// canonicalised root, every candidate canonicalised independently, the
/// candidate's *parent* required to equal the root so it cannot descend,
/// `symlink_metadata` first so a link is refused before it is resolved, no
/// recursion, and only names this module writes.
/// `a_marks_deleter_refuses_a_document` is the guard, and it is the one that
/// matters: recovering a copy — or declining to — must never remove it.
#[derive(Clone, Debug)]
pub struct Marks {
    root: PathBuf,
}

impl Marks {
    /// Build a deleter for `root`, resolving it once and for all.
    ///
    /// Fails when the directory does not exist, which is the ordinary state
    /// before the first run that ever wrote a marker.
    pub fn new(root: &Path) -> std::io::Result<Self> {
        Ok(Self {
            root: std::fs::canonicalize(root)?,
        })
    }

    /// Every marker directly inside the root.
    pub fn list(&self) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(&self.root) else {
            return Vec::new();
        };
        let mut out: Vec<PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| is_mark_name(p))
            .filter(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))
            .collect();
        // A stable order so two runs of the recovery scan list the same
        // documents in the same order.
        out.sort();
        out
    }

    /// Delete one marker, refusing anything that is not one of this directory's.
    pub fn remove(&self, candidate: &Path) -> Result<(), Refused> {
        let meta = std::fs::symlink_metadata(candidate).map_err(|e| Refused::Io(e.to_string()))?;
        if !meta.is_file() {
            return Err(Refused::NotAPlainFile);
        }
        if !is_mark_name(candidate) {
            return Err(Refused::NotASessionMark);
        }
        let resolved = std::fs::canonicalize(candidate).map_err(|e| Refused::Io(e.to_string()))?;
        if resolved.parent() != Some(self.root.as_path()) {
            return Err(Refused::Outside);
        }
        std::fs::remove_file(&resolved).map_err(|e| Refused::Io(e.to_string()))
    }
}

/// The name one run's marker takes: its token, in hex, and nothing else.
fn mark_name(token: u64) -> String {
    format!("{token:016x}.json")
}

/// True only for a name [`mark_name`] could have produced.
///
/// Deliberately strict about the stem as well as the extension. A `.json`
/// somebody dropped in the directory is not ours to delete, and this is the
/// whole of what stops [`Marks`] from being a general JSON deleter.
fn is_mark_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".json") else {
        return false;
    };
    stem.len() == 16 && stem.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Take a stopped session's marker, or answer `None` if it is not ours to
/// take.
///
/// Answered by the lock: if it can be taken, nobody holds it, and the only
/// thing that ever holds it is a running Umber. A refusal means one is still
/// running. **An error means neither**, and is read as "still running" — see
/// the module docs.
///
/// The handle is **returned rather than dropped**, and that is the point of the
/// name. A marker read as abandoned and then let go of is unlocked for as long
/// as the offer sits on screen — minutes — so a second Umber started in that
/// window would find it, read it as abandoned too, and offer the same documents
/// again. Two windows on one painting is exactly what the lock exists to
/// prevent; holding it until the offer is answered is what makes the guarantee
/// cover the whole gesture rather than the instant it was tested in.
fn claim_if_abandoned(path: &Path) -> Option<std::fs::File> {
    let file = match std::fs::File::options().read(true).write(true).open(path) {
        Ok(file) => file,
        Err(e) => {
            log::warn!("could not read {}: {e}", path.display());
            return None;
        }
    };
    match file.try_lock() {
        Ok(()) => Some(file),
        Err(std::fs::TryLockError::WouldBlock) => None,
        Err(std::fs::TryLockError::Error(e)) => {
            log::warn!(
                "could not tell whether {} belongs to a running Umber: {e}",
                path.display(),
            );
            None
        }
    }
}

/// One document a session that stopped left a copy of.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Recoverable {
    /// What the tab was called, so a never-saved document comes back as
    /// "Untitled 3" rather than as the hashed name of its copy.
    pub title: String,
    /// The file the painter chose for it, if it had one. **This** is what a
    /// recovered document's tab points at — never the copy, or a Save would
    /// write into the autosave folder.
    pub original: Option<PathBuf>,
    /// The copy to open.
    pub copy: PathBuf,
    /// How long before the scan the copy was written, from the file's own
    /// modification time — which is exactly what "when was this last
    /// autosaved" means, and is the same reading [`Reaper::expire`] ages a copy
    /// by. Taken once, like [`crate::crash::Report`]'s, rather than recomputed
    /// as the dialog sits on screen.
    pub seconds_ago: u64,
}

impl Recoverable {
    /// The sentence under the title.
    ///
    /// **It says what cannot be known.** A crash box can compare the copy's
    /// revision against the document's, because the panic hook reads a snapshot
    /// of a session that is still in memory. Nothing here can: the session that
    /// wrote this copy is gone, and whatever was painted after it was written
    /// left no record anywhere. Claiming the copy holds everything would be the
    /// one thing this feature must not do, so it says the opposite plainly.
    pub fn note(&self) -> String {
        format!(
            "Autosaved {}. Anything painted after that is not in it.",
            crate::crash::age_phrase(self.seconds_ago),
        )
    }

    /// What opening this one does to the file it belongs to, said before the
    /// click.
    ///
    /// **"Not until you save it" is the load-bearing half.** Somebody clicking
    /// Open is very often deciding *whether* they want this copy, and the
    /// answer to "does opening it replace what I already have?" has to be there
    /// before the click rather than discovered five minutes afterwards. It is
    /// true because [`Candidate::write_own_file`] makes it true — the autosave
    /// writes its own copy and leaves that file alone — rather than because a
    /// dialog says so.
    pub fn destination(&self) -> String {
        match &self.original {
            Some(path) => format!(
                "Save writes back to {}. Nothing is written there until you do.",
                crate::filedialog::shown(path),
            ),
            None => {
                "This document had never been saved, so Save will ask where to put it.".to_string()
            }
        }
    }
}

/// Everything one start-up has to offer, and which markers it came from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Offer {
    /// The markers this was read out of, to be forgotten once it is answered.
    pub marks: Vec<PathBuf>,
    pub found: Vec<Recoverable>,
    /// Documents that held unsaved work and have no copy anywhere.
    ///
    /// Named rather than passed over, exactly as [`crate::crash::Report`]'s own
    /// `at_risk` is: a box that lists two recoverable documents and says nothing
    /// about the third reads as a promise about the third.
    pub at_risk: Vec<String>,
}

impl Offer {
    /// Whether there is anything to *do* about this, which is the only reason
    /// to put a modal in front of somebody at start-up.
    ///
    /// **`at_risk` alone does not count**, and that is deliberate rather than
    /// an oversight of the rule it answers to. Naming a document with no copy
    /// exists so that a dialog offering two back does not read as a promise
    /// about the third; with nothing offered there is no such promise to
    /// correct, and what is left is a box that says work was lost and gives
    /// nobody anything to click. That box would also be the *common* case: an
    /// operating system restart force-kills applications, and Umber refuses to
    /// close while a document holds unsaved work, so an ordinary reboot leaves
    /// a marker every time.
    pub fn is_empty(&self) -> bool {
        self.found.is_empty()
    }
}

/// Is `candidate` a file an autosave could have written into `copies`?
///
/// The marker is the one thing in this module that hands over a path Umber did
/// not construct in the same breath, and [`Reaper`] already says why "the
/// callers only ever pass internal paths" is not good enough: a later change,
/// or a hand-edited file, makes it false in silence. So the copy an offer opens
/// has to be a name an autosave writes, directly inside the directory autosaves
/// go in — which is also what stops a marker naming the *painter's own*
/// document from having it opened, marked modified and offered back as a copy
/// of itself.
///
/// Compared without canonicalising, unlike `Reaper`'s, and the difference is
/// the stakes: this decides what is *read*, in a directory the user already
/// owns, where `Reaper` decides what is deleted.
fn ours(candidate: &Path, copies: &Path) -> bool {
    is_autosave_name(candidate) && candidate.parent() == Some(copies)
}

/// The rule that turns one dead session's record into what the dialog offers.
///
/// **A pure function of injected readings**, the shape
/// [`crate::update::install::detect`] keeps and for the same reason: it is the
/// only way the interesting cases — a copy that is missing, a copy older than
/// the painter's own file, a clock that has run backwards — are tested at all,
/// and none of them is a state a test can conveniently arrange on a real disk.
///
/// `read` answers "when was this file last written", or `None` where there is
/// no such file. `copies` is the directory an internal copy may be in, and
/// nothing outside it is a candidate — see [`ours`].
pub fn offer_from(
    record: &SessionRecord,
    now: SystemTime,
    copies: &Path,
    read: &dyn Fn(&Path) -> Option<SystemTime>,
) -> (Vec<Recoverable>, Vec<String>) {
    let mut found = Vec::new();
    let mut at_risk = Vec::new();
    for doc in &record.documents {
        let copy = doc
            .copy
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| ours(p, copies));
        let written = copy.as_deref().and_then(read);
        let (Some(copy), Some(written)) = (copy, written) else {
            // No copy, or one whose write never landed. Worth naming only if
            // there was something in it to lose.
            if doc.modified {
                at_risk.push(doc.title.clone());
            }
            continue;
        };
        // A marker an older build wrote may name the file another format was
        // read from, which is not one to save over. See `Session::open`.
        let original = doc
            .path
            .as_deref()
            .map(PathBuf::from)
            .filter(|p| docformat::is_named_as_document(p));
        // The painter's own file already holds everything this copy does, so
        // there is nothing to offer. Not silence about lost work: whatever was
        // painted after both were written is in neither, and no copy exists
        // that would bring it back.
        let superseded = original
            .as_deref()
            .and_then(read)
            .is_some_and(|own| own + SAME_MOMENT >= written);
        if superseded {
            continue;
        }
        found.push(Recoverable {
            title: doc.title.clone(),
            original,
            copy,
            // A copy dated in the future — a clock put back, a file restored
            // from a backup — reads as "moments ago" rather than as an error.
            seconds_ago: now
                .duration_since(written)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        });
    }
    (found, at_risk)
}

/// Read a marker, or `None` if it cannot be read as one.
///
/// A revision this build does not know is one of the `None`s, and the
/// comparison is the whole of what [`MARK_FORMAT`] is for. Unlike
/// [`crate::crash::Report`]'s — where the reader is always the same executable
/// that wrote the file — a marker genuinely is read across builds: a downgrade,
/// or a portable copy started beside an installed one. A future revision that
/// changed what a field *meant* would otherwise be read straight through.
/// **Read through the handle the lock is held on**, never by opening the path
/// again. Windows' `LockFileEx` locks the file's *bytes*, so a second handle
/// reading a marker this process has just claimed is refused outright — which
/// is a real bug and not a hypothetical: it made every offer come back empty.
/// It is also the property that stops anything reading a marker a *running*
/// Umber is in the middle of rewriting.
fn read_record(file: &mut std::fs::File, path: &Path) -> Option<SessionRecord> {
    use std::io::{Read, Seek};
    let mut text = String::new();
    file.rewind().ok()?;
    file.read_to_string(&mut text).ok()?;
    let record: SessionRecord = serde_json::from_str(&text).ok()?;
    if record.format > MARK_FORMAT {
        log::info!(
            "{} was written by a newer Umber (revision {}); leaving it alone",
            path.display(),
            record.format,
        );
        return None;
    }
    Some(record)
}

/// What every session that did not end cleanly left behind, from `dir`.
///
/// Markers belonging to a *running* Umber are left strictly alone, and the ones
/// that are not are **held** for as long as the offer they produced is on
/// screen — see [`claim_if_abandoned`].
///
/// A dead marker that turns out to offer nothing — because its copies have
/// expired, because its documents were all saved, or because it never got as
/// far as writing one — is forgotten on the spot: it names nothing, so there is
/// nothing to lose, and leaving it would mean the directory filled with markers
/// no dialog would ever answer for. One that could not be **read** is a
/// different case and is kept: it may name copies that are still there, and
/// deleting the only record of them because a power cut caught a rewrite
/// half-done is the one outcome worth a few hundred stale bytes.
fn collect_offer(dir: &Path, now: SystemTime) -> (Offer, Vec<std::fs::File>) {
    let Ok(marks) = Marks::new(dir) else {
        return (Offer::default(), Vec::new());
    };
    let mut offer = Offer::default();
    let mut held = Vec::new();
    // The copies sit in the directory the markers' own is nested in — see
    // [`SESSIONS_DIR`] — so there is still one statement of where they live.
    let copies = dir.parent().unwrap_or(dir);
    let read = |path: &Path| -> Option<SystemTime> {
        std::fs::metadata(path).ok().and_then(|m| m.modified().ok())
    };
    for path in marks.list() {
        let Some(mut lock) = claim_if_abandoned(&path) else {
            continue;
        };
        let Some(record) = read_record(&mut lock, &path) else {
            log::warn!(
                "{} could not be read; leaving it rather than losing what it names",
                path.display(),
            );
            continue;
        };
        let (found, at_risk) = offer_from(&record, now, copies, &read);
        if found.is_empty() && at_risk.is_empty() {
            // Before the removal, and not merely tidiness: Windows keeps a name
            // that still has a handle open on it, so removing first would leave
            // the marker on disk and this would find it again on every start.
            drop(lock);
            if let Err(why) = marks.remove(&path) {
                log::info!("left {} alone: {why}", path.display());
            }
            continue;
        }
        offer.marks.push(path);
        offer.found.extend(found);
        offer.at_risk.extend(at_risk);
        held.push(lock);
    }
    // Two sessions that both died with the same document open name the same
    // copy — the internal name is keyed on the document's own path. Grouped by
    // copy so the duplicates are adjacent, and freshest first within a group so
    // the one `dedup_by` keeps is the newer reading rather than an older
    // session's memory of the same file.
    offer.found.sort_by(|a, b| {
        a.copy
            .cmp(&b.copy)
            .then_with(|| a.seconds_ago.cmp(&b.seconds_ago))
    });
    offer.found.dedup_by(|a, b| a.copy == b.copy);
    // Then into the order a person would want to read them in: what was being
    // painted last, first. Sorting by the copy's *name* would order the list by
    // a hash, which is no order at all.
    offer.found.sort_by(|a, b| {
        a.seconds_ago
            .cmp(&b.seconds_ago)
            .then(a.title.cmp(&b.title))
    });
    offer.at_risk.sort();
    offer.at_risk.dedup();
    (offer, held)
}

// ---------------------------------------------------------------------------
// The scheduler
// ---------------------------------------------------------------------------

/// What the autosave knows about one open document.
#[derive(Debug)]
struct Record {
    /// Where its internal copy goes. Chosen once, on first sight.
    internal: Option<PathBuf>,
    /// When it was last written, or first seen — which is what starts its
    /// clock, so a document opened now is not written the instant it appears.
    last: Instant,
}

/// One layer of a [`Snapshot`], as the file will describe it.
#[derive(Clone, Debug)]
pub struct LayerMeta {
    pub name: String,
    pub visible: bool,
    pub opacity: f32,
    pub blend: BlendMode,
    /// The texture-array slice holding the pixels, which is what the capture
    /// reads. `None` for a folder, which holds none.
    pub slot: Option<u32>,
    /// The slice holding the layer's mask, when it has one — another slice of
    /// the same array, so it is read by exactly the same capture.
    pub mask: Option<u32>,
    /// The layer's effects, in composite order.
    ///
    /// **Here rather than read off the stack at write time**, and that is the
    /// snapshot rule this struct exists for rather than an incidental choice.
    /// An effect is derived from nothing the capture reads — no slice, no
    /// pixels — so taking it later would be free and would be *wrong*: the
    /// readback spans frames and the encode spans a thread, so a shadow dialled
    /// or switched off in between would produce a file whose parameters and
    /// whose pixels came from different moments. Exactly the reason the names
    /// are here.
    ///
    /// A `Vec` of `Copy` structs, so the clone costs what the names already
    /// cost — and it is built once every few minutes, never on a frame.
    pub effects: Vec<Effect>,
    /// What set this layer's pixels, where they were set rather than painted.
    ///
    /// **Here for exactly the reason [`LayerMeta::effects`] is here**, and the
    /// hazard is one step worse. A record is derived from nothing the capture
    /// reads, so taking it at write time would be free — and a caption re-set
    /// while the readback was crossing frames would produce a file whose record
    /// says one thing and whose pixels say another. That does not merely
    /// misdescribe the layer: `docformat` fingerprints the record against the
    /// image *it* is writing, so the two would agree, and reopening would
    /// re-render the newer text over the older pixels with nothing to say a
    /// mismatch had happened.
    ///
    /// Boxed as [`umber_core::Layer`] boxes it, so a stack of ordinary painted
    /// layers pays a pointer per layer rather than a `TextObject` per layer.
    pub text: Option<Box<TextObject>>,
    /// The paths of a vector layer, snapshotted with the names for the same
    /// reason and with a worse failure than the text record's: an edit made
    /// while the readback crosses frames would be written beside pixels it did
    /// not describe, and reopening would draw the newer paths over them.
    /// `docformat` fingerprints the record against the image it is writing, so
    /// the pair would agree and nothing would say so.
    ///
    /// Boxed as [`umber_core::Layer`] boxes it. `None` for every layer that is
    /// not a vector layer, which is nearly all of them.
    pub vector: Option<Box<umber_core::VectorObject>>,
    pub clipped: bool,
    pub locked: bool,
    pub link: Option<u8>,
    /// How deeply nested, 0 at the top level.
    pub depth: u8,
    /// This entry is a folder: no slot, no pixels, nothing to read back.
    pub folder: bool,
}

/// Everything about one document that its file will carry.
///
/// Owned rather than borrowed from the editor, and taken **once**, at the
/// moment a capture begins. The readback spans several frames and the encode a
/// background thread, so a layer renamed or reordered in between would
/// otherwise produce a file whose names and pixels came from different
/// instants. It is also what lets the scheduler be a plain `&mut` field of the
/// editor while the description of the document is read out of it.
///
/// Built once every few minutes, so the handful of `String`s cost nothing —
/// unlike [`Autosave::next_due`], which runs every frame and allocates nothing.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub id: DocId,
    /// The document's revision now. The tab's dot only comes off if it is still
    /// this when the write lands — see
    /// [`Session::mark_autosaved`](crate::session::Session::mark_autosaved).
    pub revision: u64,
    pub title: String,
    /// The file the painter chose, if the document has one.
    pub path: Option<PathBuf>,
    /// Whether [`Candidate::path`] may be **written**, as against merely named.
    ///
    /// False for exactly one case, and it is the one that would hurt: a
    /// document recovered out of an autosave copy. Its path came from a marker
    /// rather than from the painter opening or saving that file, and what it
    /// holds is by definition not what is at that path — so writing it back on
    /// a timer would replace an artist's picture with a version they had not
    /// asked for, five minutes after clicking Open to see what was in the copy,
    /// and with no history to step back through. The internal copy is still
    /// written, so nothing is lost either way. See [`crate::session::Tab`]'s
    /// `recovered`, which is what clears it: an explicit Save is the painter
    /// choosing that file for this document.
    pub write_own_file: bool,
    pub size: UVec2,
    pub background: Background,
    pub dpi: f32,
    /// The registration marks' length where the document carries them, snapshotted with the
    /// rest and written by `run_task` exactly as Save writes it: an autosave
    /// that dropped it would take the marks off the file five minutes after
    /// Save put them there.
    pub marks: Option<f32>,
    pub active_layer: usize,
    /// The lowest texture-array slice a baked effect may take —
    /// `Editor::effect_slot_base`'s number, taken here for the reason
    /// [`LayerMeta::effects`] is taken here.
    pub effect_base: u32,
    /// Bottom to top, matching `LayerStack`'s own order.
    pub layers: Vec<LayerMeta>,
}

impl Candidate {
    /// The stack as the composite pass takes it, for the flattened preview.
    pub fn draws(&self) -> Vec<umber_render::LayerDraw> {
        self.effected_draws().into_iter().map(|e| e.draw).collect()
    }

    /// The same flattening with each layer's effects beside its draw.
    ///
    /// [`Candidate::draws`] is this with the effects thrown away, so the two
    /// cannot disagree — the arrangement `Editor::effected_draws` keeps for
    /// exactly the same reason, on the live stack rather than on the snapshot.
    ///
    /// **The effects come out of the snapshot and are never read off the stack**,
    /// which is the rule this whole struct exists for: a shadow dialled or
    /// switched off while the readback was crossing frames would produce a file
    /// whose parameters and whose pixels came from different moments.
    pub fn effected_draws(&self) -> Vec<umber_render::LayerEffects<'_>> {
        self.layers
            .iter()
            .enumerate()
            // Exactly what `Editor::effected_draws` does, and for the same
            // reason: a pass-through folder is its contents composited in place,
            // so it contributes nothing but its eye. The flattened preview this
            // builds has to match the screen, so the two rules have to be the
            // same rule.
            .filter_map(|(i, l)| {
                Some(umber_render::LayerEffects {
                    draw: umber_render::LayerDraw {
                        slot: l.slot?,
                        opacity: l.opacity,
                        blend: l.blend.index(),
                        visible: self.effective_visible(i),
                        mask: l.mask,
                        clipped: l.clipped,
                    },
                    effects: &l.effects,
                })
            })
            .collect()
    }

    /// Is this entry drawn, once every folder it is inside has had its say?
    ///
    /// A second reading of `LayerStack::effective_visible`, over the snapshot
    /// rather than over the live stack — which is the point of the snapshot:
    /// the stack may have been renamed, reordered or re-nested since the
    /// capture began, and the file has to describe the instant the pixels came
    /// from. The rule itself is one line and the ancestor walk is the same walk.
    fn effective_visible(&self, index: usize) -> bool {
        let Some(entry) = self.layers.get(index) else {
            return false;
        };
        let mut want = entry.depth;
        entry.visible
            && self.layers[index + 1..].iter().all(|above| {
                if want == 0 || above.depth >= want {
                    return true;
                }
                want = above.depth;
                above.visible
            })
    }

    /// The slices the capture should read: every layer in stack order, then
    /// every mask in the same order.
    ///
    /// Masks last rather than interleaved so that a document with none reads
    /// exactly the list it always did, and so [`Candidate::mask_index`] is
    /// arithmetic rather than a second table.
    pub fn slots(&self) -> Vec<u32> {
        let masks = self.layers.iter().filter_map(|l| l.mask);
        self.layers
            .iter()
            .filter_map(|l| l.slot)
            .chain(masks)
            .collect()
    }

    /// Where entry `index`'s pixels landed in [`Candidate::slots`].
    ///
    /// **Not `index` itself once a document has folders in it.** A folder holds
    /// no slice, so it is not read back and not in the list — and an entry
    /// looked up by its stack position would then be handed the pixels of a
    /// layer below it. That is the autosave's version of the mistake the undo
    /// history's slot-to-position mapping exists to prevent, and it would write
    /// somebody's file with the layers shifted.
    pub fn pixel_index(&self, index: usize) -> Option<usize> {
        self.layers.get(index)?.slot?;
        Some(
            self.layers[..index]
                .iter()
                .filter(|l| l.slot.is_some())
                .count(),
        )
    }

    /// Where layer `index`'s mask landed in [`Candidate::slots`], if it has one.
    pub fn mask_index(&self, index: usize) -> Option<usize> {
        self.layers.get(index)?.mask?;
        let before = self.layers[..index]
            .iter()
            .filter(|l| l.mask.is_some())
            .count();
        // Past every layer slice, which is the count of entries that *have*
        // one — not the entry count, which folders inflate.
        let pixels = self.layers.iter().filter(|l| l.slot.is_some()).count();
        Some(pixels + before)
    }
}

/// A capture being read off the GPU.
#[derive(Debug)]
struct InFlight {
    doc: Candidate,
    /// Where this document's internal copy goes, resolved when the capture
    /// began. `None` on a system with no data directory.
    internal: Option<PathBuf>,
    /// The writer this capture's slices were going to died part way through it,
    /// so it can no longer produce a whole document. See
    /// [`Autosave::lose_writer`].
    ///
    /// **Marked rather than abandoned**, and the difference is the renderer's:
    /// `flight` is what `capturing_id` answers with, and `collect` reaches the
    /// canvas holding the readback only through that — so emptying it here
    /// would strand the job for the life of the renderer, which is the
    /// disowned-job bug `settle_capture` exists to undo. The capture is
    /// therefore collected exactly as usual and thrown away at the end.
    doomed: bool,
}

/// One document, ready to be written, once every slice has been encoded.
struct Task {
    doc: Candidate,
    internal: Option<PathBuf>,
    pixels: DocumentCapture,
    /// Applied after the write. `None` keeps internal copies for ever.
    expiry: Option<Duration>,
}

/// What the writer thread is told, in the order it happens.
///
/// **A protocol rather than one message, and the capture is why.** The readback
/// bands across frames, so the slices arrive one at a time over several seconds;
/// handing the writer a whole `DocumentCapture` meant every one of them was
/// resident before it started, which is
/// `docs/perf/formats-and-host-memory.md` §10.1's ten gigabytes. Each is sent as
/// it lands, encoded on the thread, and the canvas-sized buffer dropped —
/// leaving the PNG, which is what the archive was going to hold anyway.
///
/// One capture runs at a time (`begin_capture` refuses a second) and the channel
/// is in order, so the thread needs no key: [`Job::Slice`]s accumulate,
/// [`Job::Finish`] consumes them and [`Job::Abandon`] throws them away.
enum Job {
    /// One layer or mask slice, off the GPU.
    Slice {
        /// Its position in `Candidate::slots`, which is what
        /// `Candidate::pixel_index` and `mask_index` answer in.
        index: usize,
        /// Which of the two it is. The app decides, off the snapshot, because
        /// the renderer knows only that it was asked for a slot.
        mask: bool,
        size: UVec2,
        pixels: Vec<u8>,
    },
    /// Everything else about the document, once the capture is complete.
    ///
    /// The second half is held for as long as the writer is at it, which is all
    /// it is for. See [`Autosave::writing`].
    Finish(Box<Task>, Arc<()>),
    /// The capture is not coming. Drop whatever has been encoded.
    Abandon,
}

/// What the writer thread has to say when it is done.
#[derive(Clone, Debug)]
pub enum Report {
    Written {
        id: DocId,
        revision: u64,
        /// True when the document's *own* file was among the destinations,
        /// which is the only case where the tab's dot may come off.
        wrote_user_file: bool,
        /// How many internal copies the sweep deleted.
        expired: usize,
    },
    /// Something went wrong. Shown to the user once per run and then only
    /// logged: a broken autosave must never become a dialog that keeps
    /// appearing while somebody is trying to paint.
    Failed { title: String, message: String },
    /// There is no writer thread: one panicked, or one could not be started.
    /// See [`Autosave::poll`].
    ///
    /// **Not a [`Self::Failed`] naming a document**, and the difference is what
    /// the artist has to act on: one document refused is one document, where no
    /// writer at all is *every* autosave from then until one runs again. Naming
    /// a document would understate it, and by the time this is noticed the
    /// document that was being written has usually been handed over and
    /// forgotten, so there is often no honest name to give.
    ///
    /// **One variant for the two ways rather than two**, because they differ
    /// only in a detail the artist cannot act on and are identical in
    /// everything they can: nothing is being written, Umber will try again at
    /// the next attempt, and Save still works. They are also reachable one from
    /// the other — a death clears `tx` so the next `send` starts a thread, and
    /// that spawn can be the thing that fails.
    NoWriter,
}

impl Report {
    /// What the artist is told, where there is anything to tell them.
    ///
    /// Exhaustive, deliberately: a fourth report cannot be added without
    /// deciding whether it interrupts somebody who is painting. It is here
    /// rather than inlined at [`collect`] so a test can read the sentence
    /// without a device — that call site takes a `Gpu` and a canvas map.
    pub fn notice(&self) -> Option<Notice> {
        match self {
            // Nothing to say: the good case is the tab's dot coming off.
            Self::Written { .. } => None,
            Self::Failed { title, message } => Some(Notice {
                title: format!("Could not autosave “{title}”"),
                lines: vec![
                    message.clone(),
                    "Autosave will keep trying. Your work is not lost. Use \
                     File, Save to write it where you want it."
                        .to_string(),
                ],
            }),
            // **Every clause of this has to be true of all three ways in**, and
            // two earlier drafts were not. "Stopped" is false where the thread
            // could not be started; "the last copy was not written" is false
            // where the writer died between jobs with the previous document
            // safely on disk, and false again where it died holding a
            // `Report::Written` this same drain has just applied. "May not have
            // been" is what covers the set. "Will try again" is true only
            // because `poll` drops the sender — `writer` starts a thread only
            // where it is `None` — so without that half this is a promise
            // nothing keeps.
            Self::NoWriter => Some(Notice {
                title: "Autosave is not running".to_string(),
                lines: vec![
                    "Something went wrong inside Umber's autosave, so the last \
                     copy may not have been written."
                        .to_string(),
                    "Umber will try again at the next autosave. Your work is not \
                     lost. Use File, Save to write it where you want it."
                        .to_string(),
                ],
            }),
        }
    }

    /// The line the log gets and which latch holds it back, where this report
    /// is a failure.
    ///
    /// **Two latches rather than one, and that is a change of meaning.** "A
    /// failure says so once and carries on" was written for one *document*
    /// failing over and over, and folding both kinds into one latch made them
    /// compete for the run's single interruption: a writer that died would burn
    /// the slot so a later "disk full" was never shown, and an earlier per
    /// document failure would swallow the news that autosave had stopped
    /// altogether. They are different statements about different things, so
    /// each says itself once. Exhaustive for [`Self::notice`]'s reason.
    fn complaint(&self) -> Option<(Latch, String)> {
        match self {
            Self::Written { .. } => None,
            Self::Failed { title, message } => Some((
                Latch::Document,
                format!("could not autosave “{title}”: {message}"),
            )),
            Self::NoWriter => Some((
                Latch::Writer,
                "there is no autosave writer; nothing was written".to_string(),
            )),
        }
    }
}

/// Which "once per run" a failure answers to. See [`Report::complaint`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Latch {
    /// A document could not be written.
    Document,
    /// There is no writer thread at all.
    Writer,
}

/// What has already been said this run, one flag per [`Latch`].
///
/// **Named fields rather than an array indexed by `latch as usize`**, which is
/// the numeric-forcing hazard `Effect::rank` records: an index compiles for a
/// variant that has no slot, so a third `Latch` would be an out-of-bounds panic
/// on `poll` — which runs every frame. [`Autosave::latch`] is an exhaustive
/// match instead, so a third one is a compile error asking where its flag goes.
#[derive(Default)]
struct Complained {
    document: bool,
    writer: bool,
}

/// The autosave's whole state: the schedule, what is in flight, and the thread
/// that writes.
pub struct Autosave {
    pub enabled: bool,
    pub interval: Duration,
    /// How long an internal copy is kept. `None` is "for ever".
    pub expiry: Option<Duration>,

    docs: HashMap<DocId, Record>,
    flight: Option<InFlight>,
    /// Distinguishes this run's never-saved documents from a previous run's.
    token: u64,
    /// Numbers the never-saved documents within this run.
    seq: u64,
    /// Which kinds of failure have already been shown. See
    /// [`Report::complaint`] for why there are two of them.
    complained: Complained,
    /// There is no writer and the artist has not been told.
    ///
    /// A flag rather than a report pushed where it is discovered, because both
    /// discoveries happen where there is no channel left to push it down:
    /// [`Autosave::lose_writer`] has just dropped one, and
    /// [`Autosave::writer`]'s failed spawn never made one. [`Autosave::poll`]
    /// drains it.
    lost: bool,
    /// The start-up expiry sweep has run. See [`Autosave::sweep_once`].
    swept: bool,
    /// Where this run's marker goes, and where a previous run's is looked for.
    ///
    /// A field rather than a call to [`sessions_dir`] at the point of use, so a
    /// test can point the whole mechanism at a scratch directory. A test that
    /// wrote a marker into somebody's real data folder would then be found by
    /// their next start of Umber.
    pub marks_dir: Option<PathBuf>,
    /// This run's marker, held open and locked. `None` before
    /// [`Autosave::begin_run`], and on a system with no data directory.
    mark: Option<SessionMark>,
    /// Locks taken over the markers a session that stopped left, held for as
    /// long as the offer they produced is unanswered. See
    /// [`claim_if_abandoned`].
    claimed: Vec<std::fs::File>,
    /// [`Autosave::begin_run`] has run.
    begun: bool,
    /// The reduction of the tab strip the marker was last written from. See
    /// [`Autosave::note_documents`].
    noted: u64,
    /// When the last document was written, for the settings dialog.
    pub last_written: Option<Instant>,

    tx: Option<mpsc::Sender<Job>>,
    rx: Option<mpsc::Receiver<Report>>,
    waker: Option<Arc<dyn Fn() + Send + Sync>>,
    /// The last document handed to the writer, while it is still there.
    writing: Weak<()>,
}

impl std::fmt::Debug for Autosave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Autosave")
            .field("enabled", &self.enabled)
            .field("interval", &self.interval)
            .field("expiry", &self.expiry)
            .field("in_flight", &self.flight.is_some())
            .finish()
    }
}

impl Default for Autosave {
    fn default() -> Self {
        Self {
            enabled: true,
            interval: Duration::from_secs(DEFAULT_INTERVAL_MINUTES as u64 * 60),
            expiry: Some(Duration::from_secs(DEFAULT_EXPIRY_HOURS as u64 * 3600)),
            docs: HashMap::new(),
            flight: None,
            // Nanoseconds since the epoch: unique per run without a random
            // number generator, and monotonic enough that two runs a
            // millisecond apart still differ.
            token: SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map(|d| d.as_nanos() as u64)
                .unwrap_or(0),
            seq: 0,
            complained: Complained::default(),
            lost: false,
            swept: false,
            marks_dir: sessions_dir(),
            mark: None,
            claimed: Vec::new(),
            begun: false,
            // Nothing has been written down yet, so the first reading of the
            // tab strip has to count as a change whatever it comes to.
            noted: u64::MAX,
            last_written: None,
            tx: None,
            rx: None,
            waker: None,
            writing: Weak::new(),
        }
    }
}

impl Autosave {
    /// Ask to have the event loop woken when a write finishes.
    ///
    /// Under `ControlFlow::Wait` a value appearing in a channel is not an
    /// event, so without this the tab's dot would stay on until the painter
    /// happened to move the mouse. The same arrangement the update check uses.
    pub fn set_waker(&mut self, waker: Arc<dyn Fn() + Send + Sync>) {
        self.waker = Some(waker);
    }

    /// True while a document's pixels are being read off the GPU.
    pub fn capturing(&self) -> bool {
        self.flight.is_some()
    }

    /// True while the writer thread has a document to encode and write, which
    /// is seconds of work after the capture is over.
    ///
    /// Asked of the job itself rather than counted, so it is right however the
    /// writer is done with it: one job sends several reports, and one that
    /// panics sends none.
    pub fn writing(&self) -> bool {
        self.writing.strong_count() > 0
    }

    /// The document being captured, if any.
    pub fn capturing_id(&self) -> Option<DocId> {
        self.flight.as_ref().map(|f| f.doc.id)
    }

    /// Which document should be written now, if any.
    ///
    /// `quiet` is the caller's answer to "is the painter between strokes?". An
    /// autosave never starts while it is false, which is what turns "every five
    /// minutes" into "at the first quiet moment after five minutes" — and is
    /// the whole of how this avoids interrupting a stroke.
    ///
    /// Also prunes documents that have been closed, so a long session does not
    /// leak a record per tab ever opened.
    ///
    /// Takes the [`Session`] rather than a list built by the caller because
    /// this runs on **every frame**: a `Vec` of one entry per open document,
    /// allocated and thrown away sixty times a second, is exactly the kind of
    /// per-frame allocation the drawing path does not have anywhere else. What
    /// it needs is only each document's id and whether it holds work; the
    /// [`Candidate`] with everything else in it is built once, when a document
    /// is actually due.
    pub fn next_due(&mut self, now: Instant, quiet: bool, session: &Session) -> Option<DocId> {
        let tabs = session.tabs();
        self.docs.retain(|id, _| tabs.iter().any(|t| t.id == *id));
        for tab in tabs {
            self.docs.entry(tab.id).or_insert(Record {
                internal: None,
                last: now,
            });
        }
        if !self.enabled || !quiet || self.flight.is_some() {
            return None;
        }
        tabs.iter()
            .filter(|t| t.modified)
            .find(|t| {
                self.docs
                    .get(&t.id)
                    .is_some_and(|r| now.duration_since(r.last) >= self.interval)
            })
            .map(|t| t.id)
    }

    /// Note that a capture has started for `doc`.
    ///
    /// The writer is told to throw away whatever it holds, which is belt and
    /// braces: [`Self::abandon`] and [`Self::finish`] are the only two ways a
    /// capture ends and both clear it. Cheap, and it makes "the thread's
    /// accumulator belongs to the capture in flight" true locally rather than by
    /// an argument about the other two.
    pub fn begin(&mut self, doc: Candidate) {
        let internal = self.internal_path_for(&doc);
        self.send(Job::Abandon);
        self.flight = Some(InFlight {
            doc,
            internal,
            doomed: false,
        });
    }

    /// Hand one finished slice to the writer, which encodes it and drops the
    /// canvas-sized buffer.
    ///
    /// Called every frame, for whatever has come home, **before**
    /// [`Self::finish`]. Costs a channel send here; the deflate is the writer's.
    ///
    /// Which slices are masks is the snapshot's answer and not the renderer's:
    /// `Candidate::slots` puts every layer first and every mask after, so the
    /// count of entries holding a slice is the boundary.
    pub fn note_slice(&mut self, slice: umber_render::CaptureSlice) {
        let Some(flight) = self.flight.as_ref() else {
            return;
        };
        // The writer that had this capture's earlier slices is gone, so no
        // whole document can come out of it however many more arrive. The
        // buffer is dropped here rather than encoded into a fresh writer that
        // will only be told to throw it away.
        if flight.doomed {
            return;
        }
        let layers = flight
            .doc
            .layers
            .iter()
            .filter(|l| l.slot.is_some())
            .count();
        self.send(Job::Slice {
            index: slice.index,
            mask: slice.index >= layers,
            size: slice.size,
            pixels: slice.pixels,
        });
    }

    /// Give up on the capture in flight — the document is closing, is being
    /// resized, or has just been saved explicitly.
    ///
    /// The renderer's own `cancel_capture` is the caller's to make; this forgets
    /// what the pixels were going to become **and** tells the writer to throw
    /// away the slices it has already encoded. Missing the second half would
    /// leave one capture's images standing while the next filled in around them,
    /// which is a document written out of two different instants.
    pub fn abandon(&mut self) {
        self.flight = None;
        self.send(Job::Abandon);
    }

    /// Put one job on the writer's queue, starting it if this is the first.
    ///
    /// **A failed send is logged here and recovered from in [`Self::poll`]**,
    /// which is one owner rather than two. It is tempting to clear the channel
    /// on the spot so the very next job respawns, and that is the trap: the
    /// disconnect on `rx` is the *only* evidence the artist is ever told from,
    /// so a `send` that quietly replaced the pair would take the detection away
    /// from the one place that reports it. `poll` runs once a frame, so the
    /// recovery is at most a frame behind, and the jobs lost in between belong
    /// to a capture that was already going to fail.
    fn send(&mut self, job: Job) {
        match self.writer() {
            Some(tx) => {
                if tx.send(job).is_err() {
                    log::error!("the autosave writer has gone; nothing was written");
                }
            }
            None => log::error!("no autosave writer; nothing was written"),
        }
    }

    /// Restart a document's clock, because it has just been written by
    /// something else.
    ///
    /// Without this, an explicit Save leaves the document's clock as far behind
    /// as it ever was, and the very next brush stroke triggers a full autosave
    /// of a document that was written a second ago.
    pub fn defer(&mut self, id: DocId, now: Instant) {
        if let Some(record) = self.docs.get_mut(&id) {
            record.last = now;
        }
    }

    /// Make every document due at once, whatever its clock says.
    ///
    /// For an application about to be put in the background, where the next
    /// five minutes may never come. Which documents hold work, and whether the
    /// artist wants autosaving at all, is still [`Self::next_due`]'s.
    pub fn all_due(&mut self, now: Instant) {
        for record in self.docs.values_mut() {
            // A clock that cannot go back that far is a machine that has been
            // on for less than the interval. It is due when it is due.
            if let Some(last) = now.checked_sub(self.interval) {
                record.last = last;
            }
        }
    }

    /// Sweep the internal directory of anything expired, once per run.
    ///
    /// Driven from the frame loop rather than from start-up because the expiry
    /// setting comes out of the preferences file, which is read on the first
    /// frame — sweeping before that would use the default rather than the
    /// painter's choice, and switching expiry off would not take effect until
    /// the run after.
    pub fn sweep_once(&mut self) {
        if std::mem::replace(&mut self.swept, true) {
            return;
        }
        self.sweep();
    }

    /// Hand a finished capture to the writer thread and start the clock again.
    ///
    /// Returns immediately: the encode is seconds of PNG deflate and none of it
    /// belongs on the frame loop.
    pub fn finish(&mut self, pixels: DocumentCapture, now: Instant) {
        let Some(flight) = self.flight.take() else {
            return;
        };
        // **A capture whose writer died is dropped rather than written**, and
        // that is what stops one incident producing two dialogs. Sent on, it
        // would reach a fresh writer holding none of the slices the dead one
        // ate, be refused by `CaptureSource` as `NotSupplied`, and come back as
        // a `Report::Failed` naming *the document* — a second interruption,
        // blaming a painting for a thread's death, and burning the other latch
        // so a genuinely unrelated failure later in the run could never be
        // shown. The clock is still moved on, so the next attempt is a whole
        // five minutes away rather than immediate.
        if flight.doomed {
            log::warn!(
                "the autosave of “{}” is being dropped: its writer died part way through it",
                flight.doc.title,
            );
            if let Some(record) = self.docs.get_mut(&flight.doc.id) {
                record.last = now;
            }
            return;
        }
        if let Some(record) = self.docs.get_mut(&flight.doc.id) {
            record.last = now;
        }
        let task = Task {
            doc: flight.doc,
            internal: flight.internal,
            pixels,
            expiry: self.expiry,
        };
        let at_it = Arc::new(());
        self.writing = Arc::downgrade(&at_it);
        self.send(Job::Finish(Box::new(task), at_it));
    }

    /// Claim this run's marker, and collect what a session that did not end
    /// cleanly left behind. Once per run.
    ///
    /// The scan comes **before** the marker is created, which is what keeps
    /// this run's own file out of its own answer without having to name it.
    pub fn begin_run(&mut self, now: SystemTime) -> Offer {
        if std::mem::replace(&mut self.begun, true) {
            return Offer::default();
        }
        let Some(dir) = self.marks_dir.clone() else {
            return Offer::default();
        };
        let (offer, held) = collect_offer(&dir, now);
        // Held for as long as the offer is on screen, so a second Umber started
        // while somebody is reading it cannot read the same markers as
        // abandoned and offer the same documents again.
        self.claimed = held;
        match SessionMark::open(&dir, self.token) {
            Ok(mark) => self.mark = Some(mark),
            // Umber carries on without one. What is lost is the *next* start's
            // offer, not anything this session is doing — the copies are
            // written either way, and the folder is one click away in Settings.
            Err(e) => log::warn!("could not mark this session as running: {e}"),
        }
        offer
    }

    /// Take this run's marker down, because the loop finished on purpose.
    ///
    /// Called from exactly one place — see [`crate::UmberApp::ended_cleanly`] —
    /// and deliberately not from a `Drop`: a panic unwinds through destructors,
    /// so a `Drop` here would remove the very evidence that the session did not
    /// end cleanly, in precisely the case this exists for.
    pub fn end_run(&mut self) {
        let Some(mark) = self.mark.take() else {
            return;
        };
        let path = mark.path().to_path_buf();
        // The lock goes with the handle, before the file is removed.
        drop(mark);
        self.forget_marks(std::slice::from_ref(&path));
    }

    /// Forget markers that have been answered, or that this run has taken down.
    ///
    /// Every removal goes through [`Marks`], which cannot reach a document.
    pub fn forget_marks(&mut self, paths: &[PathBuf]) {
        // The offer is answered, so the locks taken over its markers go — and
        // they go *first*, because a handle still open on a file being removed
        // is the one part of this that is not the same on every platform.
        self.claimed.clear();
        let Some(dir) = self.marks_dir.as_deref() else {
            return;
        };
        let Ok(marks) = Marks::new(dir) else {
            return;
        };
        for path in paths {
            if let Err(why) = marks.remove(path) {
                log::info!("left {} alone: {why}", path.display());
            }
        }
    }

    /// Note that this document came out of `copy`, so that is the copy it goes
    /// back to.
    ///
    /// Two things it buys, and both were wrong without it. The marker would
    /// describe a freshly recovered document as having **no copy** until its
    /// first autosave, so a crash in between would put it in the next start's
    /// "Umber had no copy of this one" — while the copy it was recovered from
    /// sat in the folder. And a never-saved document, whose copy is keyed on
    /// this run rather than on a path, would otherwise be autosaved to a second
    /// file beside the one it came out of.
    pub fn adopt_copy(&mut self, id: DocId, copy: PathBuf) {
        self.docs
            .entry(id)
            .or_insert_with(|| Record {
                internal: None,
                last: Instant::now(),
            })
            .internal = Some(copy);
    }

    /// Keep the marker's description of the open documents up to date.
    ///
    /// Called **every frame** and does nothing on almost all of them: the tab
    /// strip and the copies chosen for it are reduced to one number first, and
    /// only a change to it rewrites the file. That is the same bargain
    /// [`crate::crash::note_documents`] makes, and it is what lets this sit on
    /// the drawing path — the reduction allocates nothing, and the rewrite
    /// happens on the handful of frames where a document was opened, closed,
    /// saved, first painted on, or given a copy.
    ///
    /// Keeping it current is not bookkeeping for its own sake: a document
    /// closed or saved after its copy was written must stop being offered, and
    /// this is the only thing that says so.
    pub fn note_documents(&mut self, session: &Session) {
        if self.mark.is_none() {
            return;
        }
        let mark = self.fingerprint(session);
        if self.noted == mark {
            return;
        }
        let record = self.record(session);
        let Some(file) = self.mark.as_mut() else {
            return;
        };
        match file.write(&record) {
            // Only once the write has actually landed, so a failure is retried
            // on the next frame rather than remembered as done.
            Ok(()) => self.noted = mark,
            Err(e) => log::warn!("could not update the session marker: {e}"),
        }
    }

    /// A cheap reading of what the marker would say. Allocates nothing.
    fn fingerprint(&self, session: &Session) -> u64 {
        let mut hash = digest(&(session.len() as u64).to_le_bytes());
        for tab in session.tabs() {
            let mix = |hash: u64, part: u64| hash.rotate_left(7).wrapping_add(part);
            hash = mix(hash, digest(tab.title.as_bytes()));
            hash = mix(
                hash,
                tab.path
                    .as_ref()
                    .map_or(0, |p| digest(p.as_os_str().as_encoded_bytes())),
            );
            hash = mix(hash, u64::from(tab.modified));
            hash = mix(
                hash,
                self.internal_copy(tab.id)
                    .map_or(0, |p| digest(p.as_os_str().as_encoded_bytes())),
            );
        }
        hash
    }

    fn record(&self, session: &Session) -> SessionRecord {
        SessionRecord {
            format: MARK_FORMAT,
            version: env!("CARGO_PKG_VERSION").to_string(),
            documents: session
                .tabs()
                .iter()
                .map(|tab| MarkedDocument {
                    // Bounded, for the reason every field of a crash report is:
                    // this is written from a frame loop and a tab title is a
                    // file name, which has no ceiling of its own.
                    title: tab.title.chars().take(TITLE_LIMIT).collect(),
                    path: tab.path.as_ref().map(|p| p.display().to_string()),
                    copy: self.internal_copy(tab.id).map(|p| p.display().to_string()),
                    modified: tab.modified,
                })
                .collect(),
        }
    }

    /// Delete expired internal copies, without writing anything.
    ///
    /// Called once at start-up, on the writer thread — an expiry sweep reads a
    /// directory and touches a file system, and neither belongs on the frame
    /// that is trying to put a window on screen.
    pub fn sweep(&mut self) {
        let expiry = self.expiry;
        std::thread::Builder::new()
            .name("umber-autosave-sweep".to_owned())
            .spawn(move || sweep_now(expiry))
            .map(|_| ())
            .unwrap_or_else(|e| log::warn!("could not start the autosave sweep: {e}"));
    }

    /// Collect whatever the writer thread has finished.
    ///
    /// Returns at most one message worth showing the user: a failure, once per
    /// run. Everything else goes to the caller as state to apply.
    ///
    /// **A disconnect is a report of its own, and reading it as "nothing today"
    /// was a defect.** This drained with `while let Ok(..)`, which stops on
    /// `Empty` and on `Disconnected` alike — and for this channel the second can
    /// only be the writer thread having panicked, since it ends normally only
    /// when `tx` is dropped and that happens when the whole [`Autosave`] does.
    /// Meanwhile [`Autosave::writer`] respawns only where `self.tx` is `None`,
    /// so a panicked thread left a live-looking but disconnected sender that was
    /// **never replaced**: every later capture ran in full, paid its GPU
    /// readback, and had its jobs dropped on the floor by a `send` that met the
    /// failure with a log line. Nothing was ever written again, and
    /// [`Report::Failed`] — the one route to telling the artist — travelled down
    /// the same dead channel.
    ///
    /// So the waiter notices, which is [`update::Updates::poll`]'s shape and
    /// `textpanel::Fonts::poll`'s. The receiver is taken out for the loop, for
    /// the reason that one takes its `inbox`: answering the disconnect needs
    /// `&mut self`.
    ///
    /// [`update::Updates::poll`]: crate::update::Updates::poll
    pub fn poll(&mut self) -> Vec<Report> {
        let mut out = Vec::new();
        if let Some(rx) = self.rx.take() {
            loop {
                match rx.try_recv() {
                    Ok(report) => self.note(report, &mut out),
                    // The writer is still there with nothing to say, which is
                    // almost every frame.
                    Err(mpsc::TryRecvError::Empty) => {
                        self.rx = Some(rx);
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        self.lose_writer();
                        break;
                    }
                }
            }
        }
        // **After the loop, and the reason is not the one that first went
        // here.** That comment said a `Report::Written` ahead of the disconnect
        // had to be applied before the notice, which sounds right and is not a
        // mechanism: `Written`'s `notice()` is `None`, so it can never displace
        // anything, and `collect` applies its side effects wherever it sits in
        // the batch. What actually requires this position is that `lose_writer`
        // sets the flag from *inside* the loop — drain first and a death
        // discovered this frame is not reported until the next one, which the
        // frame-loop guard's single `frame()` call would fail on. It is also
        // where a **failed spawn** lands, the one way in with no channel to
        // have read at all.
        if std::mem::take(&mut self.lost) {
            self.note(Report::NoWriter, &mut out);
        }
        if out.iter().any(|r| matches!(r, Report::Written { .. })) {
            self.last_written = Some(Instant::now());
        }
        out
    }

    /// Log a report, and pass it on unless the artist has heard enough.
    ///
    /// Two rules and each was a bug. Its own **kind** of failure says itself
    /// once a run, which is [`Report::complaint`]'s split. And **at most one
    /// failure leaves any one drain**, because `collect` shows the last notice
    /// it is handed and drops the rest: without this a `Report::Failed` arriving
    /// in the same batch as the writer's death would burn its latch without
    /// ever being seen, and could then never be shown again. The one that got
    /// there first is kept, and the second is logged and waits — its latch
    /// untouched, so it can still interrupt somebody on a later frame if it
    /// happens again.
    fn note(&mut self, report: Report, out: &mut Vec<Report>) {
        if let Some((latch, line)) = report.complaint() {
            log::warn!("{line}");
            if out.iter().any(|r| r.complaint().is_some()) {
                return;
            }
            let shown = self.latch(latch);
            if *shown {
                return;
            }
            *shown = true;
        }
        out.push(report);
    }

    /// This run's flag for one kind of failure.
    ///
    /// An exhaustive match rather than an index, for [`Complained`]'s reason.
    fn latch(&mut self, which: Latch) -> &mut bool {
        match which {
            Latch::Document => &mut self.complained.document,
            Latch::Writer => &mut self.complained.writer,
        }
    }

    /// There is no writer: one ended without being asked to, or one could not
    /// be started.
    ///
    /// **One function for both, called from both**, because the alternative is
    /// the same two lines written twice and only one of them reachable from a
    /// test. A failed spawn cannot be produced on demand — it wants a machine
    /// out of handles — so the spawn arm is a *call to this*, which the
    /// disconnect guard drives, rather than a copy of it that nothing does.
    /// That is the "make it structural and say which" rule: what a test covers
    /// here is the body, and what covers the second call site is that it is a
    /// call.
    ///
    /// **`tx` is the half that matters.** [`Autosave::writer`] starts a thread
    /// only where it is `None`, so a sender whose receiver has gone is a writer
    /// that is never started again — and every job after it silently dropped,
    /// for the rest of the run. Dropping it here is the whole of the respawn:
    /// the next `send` finds `None` and stands a fresh thread up. `rx` goes with
    /// it belt and braces — [`Self::poll`] is the only caller and has already
    /// taken it — so that this is true of the function rather than of its one
    /// call site.
    ///
    /// The capture in flight is **marked and not cleared**. Clearing `flight`
    /// would empty `capturing_id`, which is the only route `collect` has to the
    /// renderer's own job, and strand it for the life of the renderer: exactly
    /// the disowned-job bug `settle_capture` exists to undo. So the readback is
    /// collected exactly as usual and [`Self::finish`] throws it away.
    ///
    /// **Throwing it away is what stops one incident producing two dialogs.**
    /// Sent on, it would reach a fresh writer holding none of the slices the
    /// dead one ate and come back as a `Report::Failed` naming the *document* —
    /// blaming a painting for a thread's death, and burning the second latch so
    /// an unrelated failure later in the run could never be shown.
    ///
    /// That also retires a load-bearing argument rather than resting on it: a
    /// partial capture *would* have been refused, because
    /// `CaptureSource::layer_image` answers `None` for a slice it was not given
    /// and `docformat` turns that into `SaveError::NotSupplied` — but only
    /// because a missing **mask** is silently written as no mask at all, and the
    /// loss is always a *prefix* (`Candidate::slots` puts every layer before
    /// every mask, `take_capture_slice` delivers in ascending order), and a
    /// non-empty prefix contains a layer whenever the stack holds one. Three
    /// premises, one of them about a stack shape nobody has checked is
    /// impossible. Not reaching the writer needs none of them.
    fn lose_writer(&mut self) {
        self.tx = None;
        self.rx = None;
        self.lost = true;
        if let Some(flight) = self.flight.as_mut() {
            flight.doomed = true;
        }
    }

    /// Where this document's internal copy has been put, if one has been.
    ///
    /// Read by [`crate::crash`] so a crash box can name the file rather than
    /// the directory. Not the same as [`Autosave::internal_path_for`], which
    /// *chooses* a path and is therefore `&mut`: this only reports one that has
    /// already been decided, so it cannot invent a destination for a document
    /// that was never written.
    pub fn internal_copy(&self, id: DocId) -> Option<&Path> {
        self.docs.get(&id)?.internal.as_deref()
    }

    /// Where this document's internal copy goes, chosen once and remembered.
    fn internal_path_for(&mut self, doc: &Candidate) -> Option<PathBuf> {
        if let Some(existing) = self.docs.get(&doc.id).and_then(|r| r.internal.clone()) {
            return Some(existing);
        }
        let dir = internal_dir()?;
        // A document with a file is keyed on that file, so the same painting
        // always lands on the same internal copy. One that has never been saved
        // is keyed on this run and its own number: two untitled documents in a
        // session are two paintings, and an untitled document a week ago is not
        // this one either.
        let (stem, key) = match &doc.path {
            Some(path) => (
                path.file_stem()
                    .map(|s| stem_of(&s.to_string_lossy()))
                    .unwrap_or_else(|| stem_of(&doc.title)),
                digest(path.to_string_lossy().as_bytes()),
            ),
            None => {
                self.seq += 1;
                (
                    stem_of(&doc.title),
                    digest(&[self.token.to_le_bytes(), self.seq.to_le_bytes()].concat()),
                )
            }
        };
        let path = dir.join(internal_name(&stem, key));
        if let Some(record) = self.docs.get_mut(&doc.id) {
            record.internal = Some(path.clone());
        }
        Some(path)
    }

    /// The background writer, started on first use.
    ///
    /// It holds one [`Encoded`] — the slices of the capture in flight, since
    /// only one runs at a time — and the whole of what it does with a
    /// [`Job::Slice`] is encode it and let the buffer go. That is the frame-path
    /// cost of the change being zero: the drain is a pointer move and a channel
    /// send, and the deflate happens here.
    ///
    /// **When this ends unexpectedly, [`Self::poll`] is what notices**, by the
    /// `Disconnected` on `report_rx`, and [`Self::lose_writer`] is what makes
    /// the next call here start another. That sentence belongs beside the spawn
    /// rather than only beside the collector: the state a thread leaves when it
    /// dies is made here, and "who clears this" was written down long before
    /// anybody asked "who notices if it is never reached". **And when it never
    /// starts, the same function is what says so** — the failure below is the
    /// third way into the same state and the one no channel can report.
    fn writer(&mut self) -> Option<&mpsc::Sender<Job>> {
        if self.tx.is_none() {
            let (task_tx, task_rx) = mpsc::channel::<Job>();
            let (report_tx, report_rx) = mpsc::channel::<Report>();
            let waker = self.waker.clone();
            let spawned = std::thread::Builder::new()
                .name("umber-autosave".to_owned())
                .spawn(move || {
                    let mut images = Encoded::default();
                    while let Ok(job) = task_rx.recv() {
                        let (task, _at_it) = match job {
                            Job::Slice {
                                index,
                                mask,
                                size,
                                pixels,
                            } => {
                                images.add(index, mask, size, &pixels);
                                // Said out loud rather than implied: this is the
                                // moment a canvas-sized buffer stops existing.
                                drop(pixels);
                                continue;
                            }
                            Job::Abandon => {
                                images.clear();
                                continue;
                            }
                            Job::Finish(task, at_it) => (*task, at_it),
                        };
                        log::debug!(
                            "autosave writing “{}” from {} encoded slice(s), {} KB held",
                            task.doc.title,
                            images.images.iter().flatten().count(),
                            images.bytes() / 1024,
                        );
                        let reports = run_task(task, &images);
                        // Before the reports go out, so nothing of this document
                        // is still held while the next capture is starting.
                        images.clear();
                        for report in reports {
                            if report_tx.send(report).is_err() {
                                return;
                            }
                        }
                        if let Some(wake) = &waker {
                            wake();
                        }
                    }
                });
            match spawned {
                Ok(_) => {
                    self.tx = Some(task_tx);
                    self.rx = Some(report_rx);
                }
                Err(e) => {
                    // **Said, not only logged**, and this became reachable
                    // twice over when the respawn landed: a machine that
                    // refuses a thread at start-up leaves `tx` and `rx` both
                    // `None`, so `poll` reads no channel and every capture from
                    // then on is a full GPU readback thrown away in silence —
                    // bit for bit the failure the disconnect reading exists to
                    // remove, through the one door it does not cover. And a
                    // writer that dies clears `tx` precisely so this runs
                    // again, so the sentence promising Umber will try again is
                    // exactly the one a failure here would falsify.
                    log::warn!("could not start the autosave writer: {e}");
                    self.lose_writer();
                    return None;
                }
            }
        }
        self.tx.as_ref()
    }
}

// ---------------------------------------------------------------------------
// The frame loop
// ---------------------------------------------------------------------------

/// Everything the autosave does *before* the frame is submitted: start a
/// capture if one is due, and push whichever is in flight along by one step.
///
/// The copy is recorded into the frame's own encoder rather than into one of
/// its own, so it costs one command and no extra submission.
///
/// `quiet` is what stops any of this happening mid-stroke. It is the caller's
/// to decide because only the event loop knows whether the pointer is down.
pub fn drive(
    editor: &mut Editor,
    gpu: &Gpu,
    canvases: &mut HashMap<DocId, CanvasRenderer>,
    encoder: &mut wgpu::CommandEncoder,
    quiet: bool,
) {
    if let Some(id) = editor
        .autosave
        .next_due(Instant::now(), quiet, &editor.session)
        && let Some(doc) = snapshot(editor, id)
    {
        let slots = doc.slots();
        // A document with no renderer has no pixels to read — the resume path
        // rebuilds them, and until then there is nothing worth writing.
        //
        // The draw list is the *baked* one, so `mergedimage.png` shows the
        // effects the screen shows. Nothing is normally rebaked here: the frame
        // this rides in has already baked the same slices from the same
        // parameters, and an autosave only starts with the pointer up and no
        // stroke in flight, so every stamp matches. What the call is for is the
        // slot assignment, which is the renderer's and not the snapshot's.
        if canvases.get_mut(&id).is_some_and(|canvas| {
            let stack = doc.effected_draws();
            let baked = canvas.bake_effects(
                &gpu.device,
                &gpu.queue,
                encoder,
                doc.effect_base,
                &stack,
                umber_render::EffectFrame {
                    // No stroke can be in flight — `next_due` refuses one — so
                    // there is no active draw for the bake to fold a scratch in
                    // for, and `u32::MAX` is what the composite already reads as
                    // "no layer".
                    active_index: u32::MAX,
                    stroke: umber_render::StrokeStyle::default(),
                    stroke_live: false,
                },
            );
            canvas.begin_capture(&slots, &baked.draws)
        }) {
            log::debug!("autosaving “{}”", doc.title);
            editor.autosave.begin(doc);
        }
    }

    if let Some(id) = editor.autosave.capturing_id()
        && let Some(canvas) = canvases.get_mut(&id)
    {
        canvas.drive_capture(&gpu.device, &gpu.queue, encoder);
    }
}

/// Give up on the capture reading `id`, because what it is reading is about to
/// stop being what the document holds — an explicit Save, a canvas flip, a
/// resize, a document closing.
///
/// **Both halves have to be told.** The renderer gives its staging buffer back
/// and the scheduler stops waiting for pixels that are not coming; telling one
/// and not the other is a whole capture stranded. Here rather than in `app.rs`
/// so the rule can be driven by a test — `app.rs`'s `stop_autosave_of` is the
/// call site and does nothing but hand over the map.
///
/// **It takes the whole map and finds the canvas itself**, rather than being
/// handed one beside an `id`. The two would have to correspond and nothing
/// would make them: hand it the wrong canvas and it cancels one document's
/// capture while forgetting another's, which is the stranded job this whole
/// change is about, arrived at from the other side. `next_due` picks the first
/// *modified* tab and every caller passes the **active** document, so the two
/// genuinely differ in an ordinary session — this is not a hypothetical
/// mismatch. `an_interrupt_naming_another_document_leaves_the_capture_alone`
/// is the guard.
///
/// The map is an `Option` because there may be no renderer at all: the resume
/// path rebuilds them, and until then there is no capture to cancel — but the
/// scheduler still has to be told, or it waits for pixels nothing will produce.
pub fn interrupt(
    autosave: &mut Autosave,
    canvases: Option<&mut HashMap<DocId, CanvasRenderer>>,
    id: DocId,
) {
    if autosave.capturing_id() != Some(id) {
        return;
    }
    if let Some(canvas) = canvases.and_then(|c| c.get_mut(&id)) {
        canvas.cancel_capture();
    }
    autosave.abandon();
}

/// Everything the autosave does *after* the frame has been presented: map what
/// was recorded, collect what has come home, and apply whatever the writer
/// thread has finished.
///
/// Returns a message for the user, if there is one worth showing — a failure,
/// once per run. See [`Report::Failed`].
pub fn collect(
    editor: &mut Editor,
    gpu: &Gpu,
    canvases: &mut HashMap<DocId, CanvasRenderer>,
) -> Option<Notice> {
    // Here rather than at start-up: the expiry setting is read from the
    // preferences file on the first frame, and this is after it.
    editor.autosave.sweep_once();

    // The other half of "once, on the first frame": claim this run's marker,
    // and find out whether the last run put one down. Before the sweep would be
    // wrong — expiry can take the very copies an offer is about, and a dialog
    // listing a file that has just been deleted is worse than one listing
    // nothing. The sweep runs on a thread, so this is *ordering*, not a
    // guarantee; `offer_from` reads the file system rather than trusting the
    // marker, so a copy that goes in between is simply not offered.
    let offer = editor.autosave.begin_run(SystemTime::now());
    if !offer.is_empty() {
        log::info!(
            "the last session did not end cleanly: {} copy/copies to offer back, \
             {} document(s) with no copy",
            offer.found.len(),
            offer.at_risk.len(),
        );
        editor.recovery.offer(offer);
    }

    // Every frame, and free on almost all of them. What it costs on the ones
    // where it is not is one small write; what it buys is that a document
    // closed or saved since its copy was written stops being offered back.
    editor.autosave.note_documents(&editor.session);

    if let Some(id) = editor.autosave.capturing_id()
        && let Some(canvas) = canvases.get_mut(&id)
    {
        canvas.submit_capture();
        // **Drained before the collect, and that ordering is the change.**
        // Every slice that has come home goes to the writer, which encodes it
        // and drops the canvas-sized buffer — so the document is never resident
        // whole. `take_capture` hands over the flattened preview alone, and it
        // says so loudly if a slice was left behind.
        while let Some(slice) = canvas.take_capture_slice() {
            editor.autosave.note_slice(slice);
        }
        if let Some(pixels) = canvas.take_capture(&gpu.device) {
            editor.autosave.finish(pixels, Instant::now());
        } else if !canvas.capture_in_flight() {
            // The renderer gave up on it — a resize, a failed map, or edits
            // landing on slices it had already read faster than it could read
            // them again. Nothing is coming, so the scheduler must stop waiting
            // for it or this document is never autosaved again.
            //
            // **The last of those three waits and the other two do not**, and
            // the renderer is what tells them apart. An interrupted capture
            // should start again at once. One that gave up should not: the
            // document is being painted faster than it can be read, so another
            // begun on the next frame spends the same budget on the same
            // painting — every frame, for as long as somebody is working — and
            // only one capture runs at a time, so that is every other open
            // document's autosave starved by this one. `defer` puts it back to
            // the ordinary interval, which is the cadence the artist was
            // promised anyway.
            if canvas.take_capture_gave_up() {
                editor.autosave.defer(id, Instant::now());
            }
            editor.autosave.abandon();
        }
    }

    // **Every canvas, not only the one the scheduler is tracking.** A capture
    // interrupted by a Save, a canvas flip or a resize is marked abandoned on
    // the renderer and forgotten by the scheduler in the same breath — see
    // [`interrupt`] — and the renderer deliberately does not free the job
    // there, because a map may still be outstanding. The branch above reaches a
    // canvas only through `capturing_id`, which the abandon has just emptied,
    // so without this the job stays in flight for the life of the renderer:
    // `capture_in_flight` never goes false, `begin_capture` refuses, and that
    // document is never autosaved again with nothing on screen saying so.
    //
    // Free on the frames where there is nothing to settle — `settle_capture`
    // acts only on an abandoned or failed job, and answers in one `Option` test
    // otherwise — and it allocates nothing, which is what lets it sit here.
    // The canvas the scheduler *is* tracking is in the set too and needs no
    // special case: its live job is refused by that same test, and a job the
    // collect above found failed is dropped here a frame earlier than it would
    // have been rather than differently.
    //
    // **Every canvas rather than the active one is insurance, not a case
    // anybody can reach today**, and saying which is the point: every caller of
    // `interrupt` names the active document or drops the renderer a line later,
    // so narrowing this to the active canvas would pass every test. What it
    // would also do is make `collect` — which finds its canvas by
    // `capturing_id` and never by which tab is in front — depend on the tab
    // strip, so the day an interruption names a background document the bug
    // comes back with nothing to catch it.
    for canvas in canvases.values_mut() {
        canvas.settle_capture(&gpu.device);
    }

    let mut notice = None;
    for report in editor.autosave.poll() {
        // What the artist is told is `Report::notice`'s, in one exhaustive
        // place, so a report that is added cannot be one nobody decided whether
        // to interrupt somebody about.
        if let Some(said) = report.notice() {
            notice = Some(said);
        }
        match report {
            Report::Written {
                id,
                revision,
                wrote_user_file,
                ..
            } => {
                // Only a document whose *own* file was written has nothing left
                // to lose, and only if it has not moved since — an autosave
                // that took the dot off work it had not written would be worse
                // than no autosave at all.
                if wrote_user_file {
                    editor.session.mark_autosaved(id, revision);
                }
                // Where a crash box would send somebody, if the next frame
                // turns out to be the one that fails. The document's own file
                // where that was written — it is what the artist would go
                // looking for — and the internal copy otherwise, which is the
                // only destination a never-saved document has. `revision` is
                // the number the capture began with, so the box can say whether
                // the copy holds everything or is a stroke behind rather than
                // claiming work was safe when it was not.
                let written = wrote_user_file
                    .then(|| editor.session.tab_of(id).and_then(|t| t.path.clone()))
                    .flatten()
                    .or_else(|| editor.autosave.internal_copy(id).map(Path::to_path_buf));
                if let Some(path) = written {
                    crate::crash::note_autosave(id, path, revision);
                }
            }
            // Nothing to apply. What these two say is the notice above.
            Report::Failed { .. } | Report::NoWriter => {}
        }
    }
    notice
}

/// Describe one open document as its file would.
///
/// `None` when the tab has gone, which a capture that spans frames has to
/// allow for. The active document's state is live in the editor and every
/// other one is parked in its tab — see [`crate::session`].
fn snapshot(editor: &Editor, id: DocId) -> Option<Candidate> {
    let index = editor.session.tabs().iter().position(|t| t.id == id)?;
    let tab = &editor.session.tabs()[index];
    let (doc, layers) = match editor.session.parked(index) {
        Some(parked) => (&parked.doc, &parked.layers),
        None => (&editor.doc, &editor.layers),
    };
    Some(Candidate {
        id,
        revision: tab.revision,
        title: tab.title.clone(),
        path: tab.path.clone(),
        write_own_file: !tab.recovered,
        size: doc.size,
        background: doc.background,
        dpi: doc.dpi,
        marks: doc.saved_marks(),
        active_layer: layers.active_index(),
        // Snapshotted with everything else, and for the reason everything else
        // here is: the capture spans frames, so a layer added in between would
        // move it and the flattened preview would name effect slices that had
        // been reassigned.
        effect_base: layers.slot_capacity_needed() + 1,
        layers: layers
            .layers()
            .iter()
            .map(|l| LayerMeta {
                name: l.name.clone(),
                visible: l.visible,
                opacity: l.opacity,
                blend: l.blend,
                slot: l.slot(),
                mask: l.mask(),
                // Taken with the names, at the instant the capture begins —
                // see `LayerMeta::effects`.
                effects: l.effects().to_vec(),
                // And the text record with them, for the reason
                // `LayerMeta::text` gives: a record read at write time could
                // describe a caption re-set since the pixels were read, and the
                // fingerprint the writer takes would agree with it.
                text: l.text().cloned().map(Box::new),
                // And the paths, for `LayerMeta::vector`'s reason.
                vector: l.vector().cloned().map(Box::new),
                clipped: l.clipped,
                locked: l.locked,
                link: l.link,
                depth: l.depth,
                folder: l.is_folder(),
            })
            .collect(),
    })
}

// ---------------------------------------------------------------------------
// The writer thread
// ---------------------------------------------------------------------------

/// Encode one document and put it wherever it belongs.
fn run_task(task: Task, images: &Encoded) -> Vec<Report> {
    let Task {
        doc,
        internal,
        pixels,
        expiry,
    } = task;

    // The one thing that could have changed under the capture without being
    // noticed. `CanvasRenderer::resize` cancels a capture in flight, and
    // `apply_canvas` forgets it, so this cannot happen — and a file whose
    // layers were two different sizes would be silently sheared, which is not
    // a failure to leave to "cannot happen".
    //
    // **It is also the only size check left on this path**, and that is worth
    // saying: an encoded slice bypasses `docformat::resolve`, which measures a
    // fetched buffer against the canvas at the point of use. Every slice of one
    // capture comes back at one size — the capture's — so comparing that size
    // against the snapshot's is the same guarantee, made once instead of per
    // layer. What it does not cover is a *short* slice, which the capture cannot
    // produce and `LayerImage::of` refuses anyway.
    if pixels.size != doc.size {
        return vec![Report::Failed {
            title: doc.title,
            message: format!(
                "the canvas changed size while it was being written \
                 ({} x {} against {} x {})",
                pixels.size.x, pixels.size.y, doc.size.x, doc.size.y,
            ),
        }];
    }

    // A slice that would not encode refuses the whole document. A file missing
    // a layer is not a shorter file, it is a wrong one — the rule the saved
    // history lives by — and the next attempt is five minutes away.
    if let Some(what) = &images.failed {
        return vec![Report::Failed {
            title: doc.title,
            message: what.clone(),
        }];
    }

    // Zipped by `pixel_index` rather than positionally: a folder is an entry
    // with no slice, so the capture is shorter than the stack and a positional
    // zip would pair every layer above a folder with the pixels of the one
    // below it — and then truncate the top of the stack away entirely. That
    // mapping is `CaptureSource`'s now, stated once, so the layers below carry
    // no bytes at all.
    let layers: Vec<SaveLayer<'_>> = doc
        .layers
        .iter()
        .enumerate()
        .map(|(i, l)| {
            SaveLayer {
                visible: l.visible,
                opacity: l.opacity,
                // The masks are the tail of the same capture — see
                // `Candidate::slots`. A mask the capture did not bring back is
                // written as no mask at all rather than as a blank one: an autosave
                // that invented an empty mask would hide the layer it belonged to.
                // `mask_index` answers that without the bytes.
                mask: doc
                    .mask_index(i)
                    .filter(|k| images.images.get(*k).is_some_and(Option::is_some))
                    .map(|_| Canvas::Deferred),
                // The snapshot's, not the live stack's: this runs on the
                // writer thread, minutes after the document was described.
                effects: &l.effects,
                // The same, and it is the field whose absence is silent: with
                // nothing here `..SaveLayer::new` writes `None`, so a document
                // that opened as text is written back as plain paint by the
                // five-minute timer with no warning anywhere.
                text: l.text.as_deref(),
                // And the paths, equally silent: left out, the five-minute
                // timer writes a vector layer back as an ordinary one.
                vector: l.vector.as_deref(),
                clipped: l.clipped,
                locked: l.locked,
                link: l.link,
                depth: l.depth,
                folder: l.folder,
                ..SaveLayer::new(&l.name, l.blend, Canvas::Deferred)
            }
        })
        .collect();

    // No history: see the module docs. `None` writes exactly the file every
    // build before histories existed wrote, which any Umber can reopen.
    let document = SaveDocument {
        size: pixels.size,
        layers: &layers,
        active: doc.active_layer,
        background: doc.background,
        dpi: doc.dpi,
        marks: doc.marks,
        merged: Canvas::Deferred,
        history: None,
    };
    let mut source = CaptureSource {
        doc: &doc,
        images,
        merged: &pixels.merged,
    };

    let mut reports = Vec::new();
    let mut wrote_user_file = false;

    // The internal copy first. It is the one that exists for every document,
    // saved or not, and writing it before the painter's own file means a
    // failure to replace theirs still leaves a recoverable copy somewhere.
    //
    // It is also the one the archive is *encoded into*. The archive is streamed
    // into the file as it is built rather than assembled in a `Vec<u8>` first —
    // the reference document's every layer PNG at once, plus the doubling a
    // growing `Vec` costs — so there is no longer one buffer for two
    // destinations to share. What they share instead is the finished file, and
    // a copy of it is *closer* to one archive in two places than two encodings
    // would have been.
    //
    // Warnings are dropped rather than shown. They say the same thing on every
    // autosave of the same document, and an explicit Save already reports them —
    // a notice raised by a timer would be a dialog appearing over somebody's
    // canvas every five minutes.
    let mut encoded_at: Option<&Path> = None;
    if let Some(path) = &internal {
        match write_internal(path, &document, &mut source) {
            Ok(()) => encoded_at = Some(path),
            Err(message) => reports.push(Report::Failed {
                title: doc.title.clone(),
                message,
            }),
        }
    }

    // Then the document's own file, which this **overwrites without asking**.
    // That is what an autosave is; the alternative is a dialog on a timer.
    //
    // Gated, and on exactly one thing: a document recovered out of a copy has a
    // path nobody has saved to. Overwriting *without asking* is right where the
    // painter put the document at that path themselves and is not where Umber
    // did. See `Candidate::write_own_file`.
    //
    // Copied from the internal archive where there is one and encoded afresh
    // where there is not — which also covers the internal write having *failed*,
    // so a full autosave directory still leaves the painter's own file written.
    // That was true when both came off one `Vec<u8>` and it has to stay true;
    // it is only possible because the source reads a capture that is still in
    // hand rather than consuming it.
    if let Some(path) = &doc.path
        && doc.write_own_file
    {
        let written = match encoded_at {
            Some(from) => copy_archive(from, path),
            None => docformat::save_from(path, &document, &mut source).map(|_| ()),
        }
        .map_err(|e| e.to_string())
        .and_then(|()| crate::filedialog::deliver(path));
        match written {
            Ok(()) => {
                wrote_user_file = true;
                log::debug!("autosaved {}", path.display());
            }
            Err(e) => reports.push(Report::Failed {
                title: doc.title.clone(),
                message: format!("{}: {e}", crate::filedialog::shown(path)),
            }),
        }
    }

    // **`Report::Written` is a claim that a file exists, so nothing reaching
    // the disk means nothing to report.**
    //
    // It used to be free: an encode that failed returned before any of this,
    // so a `Written` could only follow bytes that had been built. Streaming
    // moved the encode *inside* the two destinations, and with the early
    // return gone every encode-class failure — a short capture, a canvas that
    // changed size, a stack too deep — fell through to an unconditional
    // `Written`. That is not merely a wrong log line: `app.rs` hands it to
    // `crash::note_autosave`, which would then name an internal copy that was
    // never written, at a revision it never held, for a crash box to offer
    // back. Same rule as `Report::rescued`'s — claiming work is safe when it
    // is not is worse than claiming nothing.
    //
    // The gate is "either destination landed" rather than the old "the encode
    // succeeded", which also closes the half that predates this: both writes
    // failing used to report `Written` too.
    //
    // **The sweep is above it and not behind it**, which is not tidiness. Expiry
    // deletes copies that are already *old*; whether this write landed is a
    // different question, and the case where neither destination did is
    // overwhelmingly the full-disk one — exactly where deleting what has expired
    // might let the next attempt through. Behind the gate, an autosave that had
    // started failing would never expire anything again until the next launch,
    // because `sweep_once` runs once a run.
    //
    // Swept against the directory the internal copy was *aimed at*, rather than
    // against a directory named separately. It is a small thing and it is the
    // same principle as `Reaper` itself: the only place expiry can reach is the
    // place Umber puts its own copies, and there is no second statement of where
    // that is to drift.
    let expired = match (&internal, expiry) {
        (Some(path), Some(max_age)) => path.parent().map(|d| sweep_with(d, max_age)).unwrap_or(0),
        _ => 0,
    };

    if !(encoded_at.is_some() || wrote_user_file) {
        return reports;
    }

    reports.push(Report::Written {
        id: doc.id,
        revision: doc.revision,
        wrote_user_file,
        expired,
    });
    reports
}

fn write_internal(
    path: &Path,
    document: &SaveDocument<'_>,
    source: &mut dyn docformat::Canvases,
) -> Result<(), String> {
    if let Some(dir) = path.parent()
        && let Err(e) = std::fs::create_dir_all(dir)
    {
        return Err(format!(
            "{} could not be created: {e}",
            crate::filedialog::shown(dir)
        ));
    }
    docformat::save_from(path, document, source)
        .map_err(|e| format!("{}: {e}", crate::filedialog::shown(path)))?;
    log::debug!("autosave copy at {}", path.display());
    Ok(())
}

/// Put the archive at `from` at `to` as well, whole or not at all.
///
/// Through `docformat::write_with`, so this is the *one* temp-and-rename and
/// not a second one — which matters more here than anywhere: what it is
/// replacing is the artist's own document.
///
/// `std::io::copy` rather than reading the archive into a `Vec<u8>` first,
/// because a `Vec` of it is exactly what streaming the encode got rid of.
fn copy_archive(from: &Path, to: &Path) -> Result<(), docformat::SaveError> {
    docformat::write_with(to, |file| {
        let mut source = std::fs::File::open(from)?;
        std::io::copy(&mut source, file)?;
        Ok(())
    })
}

/// One slice of a capture, encoded, with its canvas-sized buffer already gone.
enum SliceImage {
    Layer(docformat::LayerImage),
    Mask(docformat::MaskImage),
}

/// Every slice of the capture in flight, encoded as it arrived.
///
/// **This is what is left of `docs/perf/formats-and-host-memory.md` §10.1, and
/// it is what closes it.** The readback bands across frames, so the pixels come
/// home incrementally; held until the document was complete they were 24
/// canvases at 400 MB on the reference document. Each is encoded on the writer
/// thread the frame it lands and the buffer dropped, so what stands is the PNG —
/// which is what the archive was going to hold anyway.
///
/// It cannot simply be a `Vec` the writer walks in order, because the two orders
/// disagree: the capture reads bottom of the stack upwards and `Canvases` is
/// asked top first, then the masks are asked interleaved where the capture put
/// them all at the end. Indexed by capture position, which is what
/// `Candidate::pixel_index` and `mask_index` already answer in.
#[derive(Default)]
struct Encoded {
    images: Vec<Option<SliceImage>>,
    /// The first slice that would not encode, kept for the report.
    ///
    /// A document missing a layer is not a shorter document, it is a wrong one —
    /// the rule the saved history lives by — so one failure refuses the whole
    /// write rather than writing the rest.
    failed: Option<String>,
}

impl Encoded {
    /// Encode one slice and let its buffer go.
    fn add(&mut self, index: usize, mask: bool, size: UVec2, pixels: &[u8]) {
        let image = match mask {
            true => docformat::MaskImage::of(pixels, size).map(SliceImage::Mask),
            false => docformat::LayerImage::of(pixels, size).map(SliceImage::Layer),
        };
        match image {
            Ok(image) => {
                if self.images.len() <= index {
                    self.images.resize_with(index + 1, || None);
                }
                self.images[index] = Some(image);
            }
            Err(e) => {
                let what = format!("slice {index} could not be encoded: {e}");
                log::warn!("{what}");
                self.failed.get_or_insert(what);
            }
        }
    }

    fn clear(&mut self) {
        self.images.clear();
        self.failed = None;
    }

    /// How much is being held, for the log line that says so.
    fn bytes(&self) -> usize {
        self.images
            .iter()
            .flatten()
            .map(|i| match i {
                SliceImage::Layer(image) => image.len(),
                SliceImage::Mask(image) => image.len(),
            })
            .sum()
    }
}

/// Where an autosave's images come from: the slices already encoded, plus the
/// flattened preview, which is still pixels.
///
/// It **borrows** rather than taking, which is deliberate and is what lets the
/// painter's own file be encoded afresh when the internal copy could not be
/// written. That property survived the change to encoded slices: two passes over
/// a `LayerImage` are two `write_all`s of the same bytes.
///
/// The preview stays whole and is the one canvas this holds. It has to: the
/// archive's thumbnail is box-averaged down from its *pixels*, so a PNG of it
/// would have to be decoded again to make one.
struct CaptureSource<'a> {
    doc: &'a Candidate,
    images: &'a Encoded,
    merged: &'a [u8],
}

impl CaptureSource<'_> {
    fn image(&self, index: Option<usize>) -> Option<&SliceImage> {
        self.images.images.get(index?)?.as_ref()
    }
}

impl docformat::Canvases for CaptureSource<'_> {
    /// **Never reached, and refusing rather than answering is the point.** Every
    /// slice a capture brings back is encoded, so `layer_image` answers for one
    /// that arrived and this answers for one that did not — and a slice the
    /// capture did not bring back is refused rather than written blank, because
    /// an autosave that quietly replaced somebody's layer with nothing is the
    /// worst thing on this path and the timer's next attempt is minutes away
    /// rather than never.
    ///
    /// The sentence the artist sees is not this one — `docformat::resolve`
    /// replaces it with the layer's *name*, which this side does not have.
    fn layer(&mut self, index: usize) -> Result<Cow<'_, [u8]>, docformat::SaveError> {
        Err(docformat::SaveError::NotSupplied {
            what: format!("pixels the capture did not bring back for stack entry {index}"),
        })
    }

    fn layer_image(&mut self, index: usize) -> Option<&docformat::LayerImage> {
        match self.image(self.doc.pixel_index(index))? {
            SliceImage::Layer(image) => Some(image),
            // A mask where a layer was expected. Unreachable — `pixel_index`
            // and `mask_index` index disjoint halves of `Candidate::slots` —
            // and refusing keeps it that way rather than writing a coverage
            // plane as somebody's paint.
            SliceImage::Mask(_) => None,
        }
    }

    /// [`Self::layer`]'s twin, and unreachable for the same reason.
    fn mask(&mut self, index: usize) -> Result<Cow<'_, [u8]>, docformat::SaveError> {
        Err(docformat::SaveError::NotSupplied {
            what: format!("mask the capture did not bring back for stack entry {index}"),
        })
    }

    fn mask_image(&mut self, index: usize) -> Option<&docformat::MaskImage> {
        match self.image(self.doc.mask_index(index))? {
            SliceImage::Mask(image) => Some(image),
            SliceImage::Layer(_) => None,
        }
    }

    fn merged(&mut self) -> Result<Cow<'_, [u8]>, docformat::SaveError> {
        Ok(Cow::Borrowed(self.merged))
    }
}

/// One expiry sweep of `dir`. Returns how many were deleted.
fn sweep_with(dir: &Path, max_age: Duration) -> usize {
    // A directory that is not there is one with nothing to expire, which is the
    // ordinary state before the first autosave.
    let Ok(reaper) = Reaper::new(dir) else {
        return 0;
    };
    let done = reaper.expire(max_age, SystemTime::now());
    for (path, why) in &done.refused {
        // Logged rather than swallowed. A refusal here is either a foreign file
        // somebody dropped in the directory or a link that would have led out
        // of it, and both are worth being able to see.
        log::info!("left {} alone: {why}", path.display());
    }
    if done.deleted > 0 {
        log::info!("expired {} internal autosave(s)", done.deleted);
    }
    done.deleted
}

fn sweep_now(expiry: Option<Duration>) {
    if let Some(max_age) = expiry
        && let Some(dir) = internal_dir()
    {
        sweep_with(&dir, max_age);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A scratch directory of this test's own.
    ///
    /// Keyed by process id as well as by name, because the name alone is the
    /// same path in every checkout: several worktrees running `cargo test` at
    /// once — which is how this project is worked on — then share one
    /// directory, and the `remove_dir_all` below wipes it out from under
    /// another run. The symptom is a reaper reporting `Access is denied
    /// (os error 5)` on a file it did create, which reads as a bug in the
    /// code under test rather than in the harness.
    fn scratch(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("umber-autosave-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch directory");
        dir
    }

    fn touch(path: &Path, age: Duration) {
        std::fs::write(path, b"not really an archive").expect("write");
        // `set_modified` rather than waiting: an expiry test that slept for its
        // own threshold would be a test nobody runs.
        let when = SystemTime::now() - age;
        std::fs::File::options()
            .write(true)
            .open(path)
            .expect("open")
            .set_modified(when)
            .expect("set mtime");
    }

    #[test]
    fn a_reaper_refuses_a_path_outside_its_root() {
        // The rule the whole feature rests on. Expiry must never be able to
        // reach a file the painter chose the location of, and it must be
        // refused *structurally* — not because today's callers happen to pass
        // internal paths only.
        let root = scratch("root");
        let elsewhere = scratch("elsewhere");
        let painting = elsewhere.join("hands.ora");
        std::fs::write(&painting, b"an afternoon").expect("write");

        let reaper = Reaper::new(&root).expect("reaper");
        assert_eq!(reaper.remove(&painting), Err(Refused::Outside));
        assert!(
            painting.exists(),
            "the reaper deleted a file outside itself"
        );

        // And the ways round it: a relative path, a walk up and back down, and
        // a name inside a subdirectory of the root.
        let up = root.join("..").join(
            elsewhere
                .file_name()
                .map(std::ffi::OsStr::to_os_string)
                .expect("a name"),
        );
        assert_eq!(reaper.remove(&up.join("hands.ora")), Err(Refused::Outside));
        assert!(painting.exists());

        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).expect("nested");
        let inner = nested.join("deep.ora");
        std::fs::write(&inner, b"still not yours").expect("write");
        assert_eq!(
            reaper.remove(&inner),
            Err(Refused::Outside),
            "the reaper must not descend"
        );
        assert!(inner.exists());

        // A directory is not a candidate either, whatever it is called.
        let dressed = root.join("looks-like-one.ora");
        std::fs::create_dir_all(&dressed).expect("directory");
        assert_eq!(reaper.remove(&dressed), Err(Refused::NotAPlainFile));
        assert!(dressed.exists());

        // Nor is a file that is not one of ours.
        let foreign = root.join("notes.txt");
        std::fs::write(&foreign, b"hello").expect("write");
        assert_eq!(reaper.remove(&foreign), Err(Refused::NotAnAutosave));
        assert!(foreign.exists());

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&elsewhere);
    }

    #[test]
    fn a_documents_own_file_survives_its_internal_copy_expiring() {
        // The case the rule exists for: a painting saved where the painter put
        // it, plus the internal copy Umber keeps beside it. Expiry takes the
        // copy and must not so much as look at the original.
        let internal = scratch("expiry-internal");
        let documents = scratch("expiry-documents");

        let theirs = documents.join("hands.ora");
        touch(&theirs, Duration::from_secs(400 * 24 * 3600));
        let ours = internal.join("hands-0123456789abcdef.ora");
        touch(&ours, Duration::from_secs(400 * 24 * 3600));

        let reaper = Reaper::new(&internal).expect("reaper");
        let done = reaper.expire(Duration::from_secs(30 * 24 * 3600), SystemTime::now());

        assert_eq!(done.deleted, 1, "{done:?}");
        assert!(!ours.exists(), "the internal copy should have expired");
        assert!(
            theirs.exists(),
            "expiry reached a file the painter chose the location of"
        );

        let _ = std::fs::remove_dir_all(&internal);
        let _ = std::fs::remove_dir_all(&documents);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_directory_is_refused_rather_than_followed() {
        // The subtle way a contained reaper stops being contained. A symbolic
        // link inside its own directory, pointing at a painting outside it,
        // looks like an ordinary candidate to anything that does not resolve.
        let internal = scratch("link-internal");
        let documents = scratch("link-documents");
        let painting = documents.join("hands.ora");
        touch(&painting, Duration::from_secs(400 * 24 * 3600));

        let link = internal.join("hands-aaaaaaaaaaaaaaaa.ora");
        std::os::unix::fs::symlink(&painting, &link).expect("symlink");

        let reaper = Reaper::new(&internal).expect("reaper");
        assert_eq!(reaper.remove(&link), Err(Refused::NotAPlainFile));

        let done = reaper.expire(Duration::from_secs(30 * 24 * 3600), SystemTime::now());
        assert_eq!(done.deleted, 0, "{done:?}");
        assert!(painting.exists(), "expiry followed a link out of its root");
        assert!(link.exists());

        let _ = std::fs::remove_dir_all(&internal);
        let _ = std::fs::remove_dir_all(&documents);
    }

    #[test]
    fn only_what_is_actually_old_is_expired() {
        let internal = scratch("age");
        let old = internal.join("old-1111111111111111.ora");
        let fresh = internal.join("fresh-2222222222222222.ora");
        let leftover = internal.join("old-3333333333333333.ora.saving");
        touch(&old, Duration::from_secs(31 * 24 * 3600));
        touch(&fresh, Duration::from_secs(60));
        touch(&leftover, Duration::from_secs(31 * 24 * 3600));

        let reaper = Reaper::new(&internal).expect("reaper");
        let done = reaper.expire(Duration::from_secs(30 * 24 * 3600), SystemTime::now());

        assert_eq!(done.deleted, 2, "{done:?}");
        assert!(!old.exists());
        assert!(
            !leftover.exists(),
            "a temporary left by a write that died should expire too"
        );
        assert!(fresh.exists(), "a fresh autosave was deleted");

        let _ = std::fs::remove_dir_all(&internal);
    }

    #[test]
    fn a_file_dated_in_the_future_is_kept_rather_than_treated_as_ancient() {
        // A clock put back, or a copy restored from a backup. Leaning towards
        // keeping is the only defensible direction for something that deletes.
        let internal = scratch("future");
        let path = internal.join("ahead-4444444444444444.ora");
        std::fs::write(&path, b"tomorrow").expect("write");
        std::fs::File::options()
            .write(true)
            .open(&path)
            .expect("open")
            .set_modified(SystemTime::now() + Duration::from_secs(3600))
            .expect("set mtime");

        let reaper = Reaper::new(&internal).expect("reaper");
        let done = reaper.expire(Duration::from_secs(1), SystemTime::now());
        assert_eq!(done.deleted, 0, "{done:?}");
        assert!(path.exists());

        let _ = std::fs::remove_dir_all(&internal);
    }

    /// A marker read the way a start-up reads one: through a handle of its
    /// own, no lock involved, because in a test nothing is holding it.
    fn record_at(path: &Path) -> Option<SessionRecord> {
        let mut file = std::fs::File::options().read(true).open(path).ok()?;
        read_record(&mut file, path)
    }

    fn candidate(id: DocId, title: &str) -> Candidate {
        Candidate {
            id,
            revision: 0,
            title: title.to_string(),
            path: None,
            write_own_file: true,
            size: UVec2::splat(8),
            background: Background::Transparent,
            dpi: 72.0,
            marks: None,
            active_layer: 0,
            effect_base: 2,
            layers: vec![LayerMeta {
                name: "Layer 1".to_string(),
                visible: true,
                opacity: 1.0,
                blend: BlendMode::Normal,
                slot: Some(0),
                depth: 0,
                folder: false,
                mask: None,
                effects: Vec::new(),
                text: None,
                vector: None,
                clipped: false,
                locked: false,
                link: None,
            }],
        }
    }

    /// A session of `count` documents, every one of them holding work.
    fn session_of(count: usize) -> Session {
        let mut session = Session::default();
        session.mark_modified();
        for i in 1..count {
            session.open(
                format!("Untitled {}", i + 1),
                None,
                crate::session::DocumentState::blank(umber_core::Document::new(8, 8)),
            );
            session.mark_modified();
        }
        session
    }

    #[test]
    fn nothing_is_due_until_the_interval_has_passed() {
        let session = session_of(1);
        let id = session.active_id();
        let mut autosave = Autosave {
            interval: Duration::from_secs(300),
            ..Autosave::default()
        };
        let start = Instant::now();

        assert_eq!(
            autosave.next_due(start, true, &session),
            None,
            "the clock starts when the document is first seen"
        );
        assert_eq!(
            autosave.next_due(start + Duration::from_secs(299), true, &session),
            None
        );
        assert_eq!(
            autosave.next_due(start + Duration::from_secs(300), true, &session),
            Some(id)
        );
    }

    #[test]
    fn an_autosave_waits_for_a_quiet_moment_rather_than_interrupting_a_stroke() {
        // The whole of how this avoids dropping a stroke: the timer decides
        // when it is *wanted*, and the pointer decides when it may happen.
        let session = session_of(1);
        let id = session.active_id();
        let mut autosave = Autosave {
            interval: Duration::from_secs(1),
            ..Autosave::default()
        };
        let start = Instant::now();
        autosave.next_due(start, true, &session);

        let later = start + Duration::from_secs(60);
        assert_eq!(
            autosave.next_due(later, false, &session),
            None,
            "an autosave started in the middle of a stroke"
        );
        assert_eq!(autosave.next_due(later, true, &session), Some(id));
    }

    /// Going into the background does not wait for the clock, and does not
    /// overrule the artist who switched autosaving off.
    #[test]
    fn everything_is_due_when_the_application_is_about_to_be_stopped() {
        let session = session_of(1);
        let id = session.active_id();
        // Short, so an `Instant` can be wound back by it on a machine that has
        // only just been started.
        let mut autosave = Autosave {
            interval: Duration::from_secs(2),
            ..Autosave::default()
        };
        let now = Instant::now();
        assert_eq!(autosave.next_due(now, true, &session), None);
        autosave.all_due(now);
        assert_eq!(autosave.next_due(now, true, &session), Some(id));

        autosave.enabled = false;
        autosave.all_due(now);
        assert_eq!(autosave.next_due(now, true, &session), None);
    }

    #[test]
    fn a_document_with_nothing_to_lose_is_left_alone() {
        let session = Session::default();
        let mut autosave = Autosave::default();
        let start = Instant::now();
        autosave.next_due(start, true, &session);
        assert_eq!(
            autosave.next_due(start + Duration::from_secs(3600), true, &session),
            None
        );
    }

    #[test]
    fn switching_it_off_stops_it_dead() {
        let session = session_of(1);
        let mut autosave = Autosave {
            enabled: false,
            ..Autosave::default()
        };
        let start = Instant::now();
        autosave.next_due(start, true, &session);
        assert_eq!(
            autosave.next_due(start + Duration::from_secs(3600), true, &session),
            None
        );
    }

    #[test]
    fn every_open_document_gets_its_turn() {
        // One at a time, so two documents never contend for the GPU readback —
        // but both are written, which is the point of doing this per document
        // rather than only for the tab in front.
        let session = session_of(2);
        let first = session.tabs()[0].id;
        let second = session.tabs()[1].id;
        let mut autosave = Autosave {
            interval: Duration::from_secs(60),
            ..Autosave::default()
        };
        let start = Instant::now();
        autosave.next_due(start, true, &session);

        let due = start + Duration::from_secs(61);
        assert_eq!(autosave.next_due(due, true, &session), Some(first));
        autosave.begin(candidate(first, "Untitled 1"));
        assert_eq!(
            autosave.next_due(due, true, &session),
            None,
            "a second capture was started while one was in flight"
        );
        autosave.abandon();
        // With the first one's clock restarted, the second is the one due.
        autosave.docs.get_mut(&first).expect("a record").last = due;
        assert_eq!(autosave.next_due(due, true, &session), Some(second));
    }

    #[test]
    fn a_closed_document_is_forgotten() {
        let mut session = session_of(2);
        let mut autosave = Autosave::default();
        let now = Instant::now();
        autosave.next_due(now, true, &session);
        assert_eq!(autosave.docs.len(), 2);

        session.remove(0);
        autosave.next_due(now, true, &session);
        assert_eq!(autosave.docs.len(), 1, "a closed document was remembered");
    }

    #[test]
    fn one_documents_internal_copy_keeps_its_name() {
        // The same painting has to land on the same file every time, or the
        // directory fills with copies of one document and the expiry sweep
        // becomes the only thing keeping it in check.
        let session = session_of(1);
        let id = session.active_id();
        let mut autosave = Autosave::default();
        autosave.next_due(Instant::now(), true, &session);

        let candidate = candidate(id, "Untitled 1");
        let first = autosave.internal_path_for(&candidate);
        let second = autosave.internal_path_for(&candidate);
        assert_eq!(first, second);
        // A machine with no data directory must produce a document with no
        // internal copy rather than a panic.
        if let Some(path) = first {
            assert!(path.to_string_lossy().ends_with(".ora"), "{path:?}");
        }
    }

    #[test]
    fn a_documents_own_path_decides_its_internal_name_across_runs() {
        // Two `Autosave`s stand in for two runs of the application. A document
        // reopened tomorrow has to autosave over yesterday's copy rather than
        // beside it.
        let session = session_of(1);
        let id = session.active_id();
        let path = PathBuf::from("/work/studies/hands.ora");
        let mut candidate = candidate(id, "hands.ora");
        candidate.path = Some(path);

        let mut monday = Autosave::default();
        monday.next_due(Instant::now(), true, &session);
        let mut tuesday = Autosave::default();
        tuesday.next_due(Instant::now(), true, &session);

        assert_eq!(
            monday.internal_path_for(&candidate),
            tuesday.internal_path_for(&candidate),
        );
    }

    #[test]
    fn two_never_saved_documents_do_not_share_one_internal_copy() {
        let session = session_of(2);
        let first = session.tabs()[0].id;
        let second = session.tabs()[1].id;
        let mut autosave = Autosave::default();
        autosave.next_due(Instant::now(), true, &session);
        let a = autosave.internal_path_for(&candidate(first, "Untitled 1"));
        let b = autosave.internal_path_for(&candidate(second, "Untitled 2"));
        assert_ne!(a, b);
    }

    /// A one-pixel document's worth of pixels, as the capture hands them over:
    /// the preview whole, and one layer slice already encoded.
    ///
    /// Through `Encoded::add` rather than by building a `LayerImage` here, so
    /// what these tests drive is the same encode the writer thread runs.
    fn one_pixel_capture() -> (DocumentCapture, Encoded) {
        let mut images = Encoded::default();
        images.add(0, false, UVec2::ONE, &[200, 40, 40, 255]);
        (
            DocumentCapture {
                size: UVec2::ONE,
                merged: vec![200, 40, 40, 255],
            },
            images,
        )
    }

    /// [`run_task`] with the pair [`one_pixel_capture`] hands back.
    ///
    /// A helper rather than three lines at each of the eleven call sites, and
    /// it keeps the call readable where the only thing a test varies is the
    /// document, where it goes, and how long a copy is kept.
    fn run_one_pixel(
        doc: Candidate,
        internal: Option<PathBuf>,
        expiry: Option<Duration>,
    ) -> Vec<Report> {
        let (pixels, images) = one_pixel_capture();
        run_task(
            Task {
                doc,
                internal,
                pixels,
                expiry,
            },
            &images,
        )
    }

    #[test]
    fn a_saved_document_is_written_to_its_own_file_and_to_the_internal_copy() {
        // Both destinations, one encode, and both openable afterwards. The
        // painter's own file is *overwritten without asking* — that is what an
        // autosave is, and this is the test that says so out loud.
        let internal = scratch("write-internal");
        let documents = scratch("write-documents");
        let theirs = documents.join("hands.ora");
        std::fs::write(&theirs, b"the previous version").expect("write");

        let mut doc = candidate(Session::default().active_id(), "hands.ora");
        doc.path = Some(theirs.clone());
        doc.size = UVec2::ONE;
        let ours = internal.join("hands-5555555555555555.ora");

        let reports = run_one_pixel(doc, Some(ours.clone()), None);

        assert!(
            reports.iter().all(|r| !matches!(r, Report::Failed { .. })),
            "{reports:?}",
        );
        assert!(matches!(
            reports.last(),
            Some(Report::Written {
                wrote_user_file: true,
                ..
            })
        ));
        // Openable by Umber's own reader, which is the only test of a saved
        // file that means anything.
        assert!(umber_core::docimport::import(&theirs).is_ok());
        assert!(umber_core::docimport::import(&ours).is_ok());
        // And the temporary neighbour the atomic write goes through is gone,
        // in both directories. A substring sweep rather than an exact name:
        // `docformat::write_with`'s temporary carries a process id and a
        // counter now, so naming `"hands.ora.saving"` would pass whatever was
        // left behind — and it is `is_autosave_name`'s job to recognise the
        // same shape, which `an_autosave_name_is_the_archive_or_its_temporary`
        // pins.
        for dir in [&documents, &internal] {
            let left: Vec<String> = std::fs::read_dir(dir)
                .unwrap()
                .filter_map(Result::ok)
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.contains(".saving"))
                .collect();
            assert!(left.is_empty(), "a temporary was left in {dir:?}: {left:?}");
        }

        let _ = std::fs::remove_dir_all(&internal);
        let _ = std::fs::remove_dir_all(&documents);
    }

    /// A writer that panicked leaves the artist told and another one started.
    ///
    /// **Every capture went on running and nothing was ever written.**
    /// [`Autosave::writer`] respawns only where `self.tx` is `None`, so a
    /// panicked thread left a live-looking but disconnected sender that was
    /// never replaced: `next_due` nominated, `begin_capture` succeeded, the
    /// readback banded across frames at its full cost, and `finish` posted the
    /// task into a dead channel. `poll` read the same dead channel, so
    /// [`Report::Failed`] — the one route to the artist — could not arrive
    /// either. For the rest of the run the painter was paying for an autosave
    /// they were not getting, with nothing on screen saying so.
    ///
    /// Both halves are needed and only the second catches the whole bug: a
    /// respawn that stayed silent would leave somebody in exactly that position
    /// until the next attempt, and a notice with no respawn would be a sentence
    /// promising something nothing does. So this reads the **notice** rather
    /// than the flag, and then drives a real capture all the way to a file on
    /// disk — which is the only claim that means the writer is genuinely back.
    ///
    /// What it deliberately does **not** claim is that anything shows that
    /// notice: `Report::notice` is a sentence and `collect` is what puts it in
    /// front of somebody. That is
    /// `a_writer_that_dies_reaches_the_artist_through_the_frame_loop`, which
    /// needs a device — the two together are the rule, and neither is it alone.
    #[test]
    fn an_autosave_whose_writer_vanished_says_so_and_starts_another() {
        let internal = scratch("vanished-internal");
        let sessions = scratch("vanished-sessions");
        let session = session_of(1);
        let id = session.active_id();

        let mut autosave = Autosave {
            interval: Duration::ZERO,
            expiry: None,
            marks_dir: Some(sessions.clone()),
            ..Autosave::default()
        };
        autosave.next_due(Instant::now(), true, &session);
        let ours = internal.join("Untitled 1-4444444444444444.ora");
        autosave.docs.get_mut(&id).expect("a record").internal = Some(ours.clone());

        // A writer that has panicked. A real thread rather than two dropped
        // channel ends, because the claim is about a panic and that the two
        // leave the same state is the thing to check rather than assume: the
        // unwind is what drops both, having sent nothing. Joined first, so
        // nothing below races it. Its message goes to stderr through the
        // default hook, which the harness captures.
        let (task_tx, task_rx) = mpsc::channel::<Job>();
        let (report_tx, report_rx) = mpsc::channel::<Report>();
        let dead = std::thread::Builder::new()
            .name("umber-autosave-test".to_owned())
            .spawn(move || {
                let _ends = (task_rx, report_tx);
                panic!("the autosave writer panicked part way through a document");
            })
            .expect("a writer thread");
        assert!(dead.join().is_err(), "the writer was supposed to panic");
        autosave.tx = Some(task_tx);
        autosave.rx = Some(report_rx);
        autosave.lost = false;

        // What the artist is told. Read as the notice rather than the variant,
        // because a report nothing turns into a sentence is a failure nobody
        // hears about — which is the defect, one level along.
        let reports = autosave.poll();
        let said: Vec<Notice> = reports.iter().filter_map(Report::notice).collect();
        assert_eq!(said.len(), 1, "the artist was not told once: {reports:?}");
        assert!(
            said[0].title.contains("Autosave"),
            "the notice does not say what stopped: {:?}",
            said[0],
        );
        assert!(
            said[0]
                .lines
                .iter()
                .any(|l| l.contains("not have been written")),
            "the notice does not say the copy may be missing: {:?}",
            said[0],
        );
        assert!(
            said[0].lines.iter().any(|l| l.contains("File, Save")),
            "the notice leaves the artist nothing to do: {:?}",
            said[0],
        );
        // A per-document failure afterwards must still be able to speak: the
        // two failures answer to different latches, so a dead writer does not
        // spend the run's one "disk full".
        assert!(
            !*autosave.latch(Latch::Document),
            "a dead writer burned the latch a document failure needs",
        );

        // And the promise that notice makes, kept: an ordinary capture behind
        // it is written by a writer that had to be started again.
        let mut doc = candidate(id, "Untitled 1");
        doc.size = UVec2::ONE;
        autosave.begin(doc);
        autosave.note_slice(umber_render::CaptureSlice {
            index: 0,
            size: UVec2::ONE,
            pixels: vec![200, 40, 40, 255],
        });
        autosave.finish(
            DocumentCapture {
                size: UVec2::ONE,
                merged: vec![200, 40, 40, 255],
            },
            Instant::now(),
        );

        let mut reports = Vec::new();
        for _ in 0..2000 {
            reports.extend(autosave.poll());
            if !reports.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            reports.iter().any(|r| matches!(r, Report::Written { .. })),
            "no second writer was ever started: {reports:?}",
        );
        assert!(ours.exists(), "the internal copy was never written");

        let _ = std::fs::remove_dir_all(&internal);
        let _ = std::fs::remove_dir_all(&sessions);
    }

    /// The machine is not measured while a document is being encoded, which
    /// goes on for seconds after the capture is over. Android starts one as a
    /// dialog opens.
    #[test]
    fn a_document_still_being_written_is_not_a_quiet_machine() {
        let mut editor = crate::editor::Editor::default();
        // The writer's end of the channel, held here so that it takes as long
        // as this test likes.
        let (tx, jobs) = mpsc::channel::<Job>();
        let (_reports, rx) = mpsc::channel::<Report>();
        editor.autosave.tx = Some(tx);
        editor.autosave.rx = Some(rx);
        assert_eq!(editor.measure_busy(), None);

        let mut doc = candidate(editor.session.active_id(), "Untitled 1");
        doc.size = UVec2::ONE;
        editor.autosave.begin(doc);
        editor.autosave.finish(
            DocumentCapture {
                size: UVec2::ONE,
                merged: vec![200, 40, 40, 255],
            },
            Instant::now(),
        );
        assert!(!editor.autosave.capturing());
        assert_eq!(editor.measure_busy(), Some(crate::perf::Busy::Saving));
        // Dropped unfinished, as a writer that panics drops it.
        drop(jobs.try_iter().collect::<Vec<_>>());
        assert_eq!(editor.measure_busy(), None);
    }

    /// A capture whose writer died is dropped, not blamed on its document.
    ///
    /// **One incident, one dialog.** The capture in flight when a writer dies
    /// cannot be abandoned — `flight` is what `capturing_id` answers with, and
    /// `collect` reaches the renderer's readback only through that, so emptying
    /// it strands the job for the life of the renderer. So it is *marked*, and
    /// `finish` throws it away. Sent on instead, it would reach a fresh writer
    /// holding none of the slices the dead one ate, be refused as
    /// `NotSupplied`, and come back as a `Report::Failed` naming the document —
    /// a second interruption, blaming a painting for a thread's death, and
    /// spending the other latch so an unrelated failure later in the run could
    /// never be shown.
    ///
    /// Driven as the real sequence: a capture part way home, its writer dying
    /// under it, and the rest of the slices arriving afterwards.
    #[test]
    fn a_capture_whose_writer_died_is_dropped_rather_than_blamed_on_its_document() {
        let internal = scratch("doomed-internal");
        let sessions = scratch("doomed-sessions");
        let session = session_of(1);
        let id = session.active_id();

        let mut autosave = Autosave {
            interval: Duration::ZERO,
            expiry: None,
            marks_dir: Some(sessions.clone()),
            ..Autosave::default()
        };
        autosave.next_due(Instant::now(), true, &session);
        let ours = internal.join("Untitled 1-5555555555555555.ora");
        autosave.docs.get_mut(&id).expect("a record").internal = Some(ours.clone());

        let mut doc = candidate(id, "Untitled 1");
        doc.size = UVec2::ONE;
        autosave.begin(doc);

        // The writer this capture's slices were going to, dead under it.
        let (task_tx, task_rx) = mpsc::channel::<Job>();
        let (report_tx, report_rx) = mpsc::channel::<Report>();
        let dead = std::thread::Builder::new()
            .name("umber-autosave-test".to_owned())
            .spawn(move || {
                let _ends = (task_rx, report_tx);
                panic!("the autosave writer panicked part way through a document");
            })
            .expect("a writer thread");
        assert!(dead.join().is_err(), "the writer was supposed to panic");
        autosave.tx = Some(task_tx);
        autosave.rx = Some(report_rx);
        autosave.lost = false;

        let told = autosave.poll();
        assert_eq!(
            told.iter().filter_map(Report::notice).count(),
            1,
            "the writer's death was not reported: {told:?}",
        );

        // The rest of the capture comes home as it always would, and is
        // finished as it always would be.
        autosave.note_slice(umber_render::CaptureSlice {
            index: 0,
            size: UVec2::ONE,
            pixels: vec![200, 40, 40, 255],
        });
        autosave.finish(
            DocumentCapture {
                size: UVec2::ONE,
                merged: vec![200, 40, 40, 255],
            },
            Instant::now(),
        );

        // Nothing more is said, and nothing half-written is left behind.
        let mut later = Vec::new();
        for _ in 0..200 {
            later.extend(autosave.poll());
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            !later.iter().any(|r| matches!(r, Report::Failed { .. })),
            "a document was blamed for its writer dying: {later:?}",
        );
        assert!(
            !*autosave.latch(Latch::Document),
            "one incident spent both latches, so a later disk failure is silent",
        );
        assert!(
            !ours.exists(),
            "a capture missing its earlier slices was written out anyway",
        );

        let _ = std::fs::remove_dir_all(&internal);
        let _ = std::fs::remove_dir_all(&sessions);
    }

    /// Each kind of failure says itself once, and neither spends the other's
    /// turn.
    ///
    /// **Three rules, and every one of them was a bug on the way here.** One
    /// latch for both meant a writer's death burned the run's single
    /// interruption so a later "disk full" was never shown, and an earlier
    /// document failure swallowed the news that autosave had stopped
    /// altogether. Latching without being shown is the same harm one step in:
    /// `collect` keeps the last notice it is handed and drops the rest, so two
    /// failures in one drain spent two latches to show one dialog. And a
    /// `Report::Written` must touch neither, or a document that saved perfectly
    /// would quietly use up the run's warning.
    ///
    /// Driven through `note`, which is where all three live, and reading what
    /// comes *out* — a report the artist is shown — rather than the flags.
    #[test]
    fn each_kind_of_failure_says_itself_once_and_neither_spends_the_others_turn() {
        let failed = || Report::Failed {
            title: "Sketch".to_owned(),
            message: "the disk is full".to_owned(),
        };
        let written = || Report::Written {
            id: Session::default().active_id(),
            revision: 0,
            wrote_user_file: true,
            expired: 0,
        };

        let mut autosave = Autosave {
            marks_dir: Some(scratch("latches-sessions")),
            ..Autosave::default()
        };

        // A document failure is shown, and then not again.
        let mut out = Vec::new();
        autosave.note(failed(), &mut out);
        assert_eq!(out.len(), 1, "a document failure was never shown");
        let mut twice = Vec::new();
        autosave.note(failed(), &mut twice);
        assert!(
            twice.is_empty(),
            "the artist was interrupted twice for one kind of failure",
        );

        // The writer's turn is untouched by any of that.
        let mut writer = Vec::new();
        autosave.note(Report::NoWriter, &mut writer);
        assert_eq!(
            writer.len(),
            1,
            "a document failure spent the interruption a dead writer needs",
        );

        // A written document costs nothing.
        let mut fresh = Autosave {
            marks_dir: Some(scratch("latches-sessions-2")),
            ..Autosave::default()
        };
        let mut good = Vec::new();
        fresh.note(written(), &mut good);
        assert_eq!(good.len(), 1, "a written document was swallowed");
        let mut after = Vec::new();
        fresh.note(failed(), &mut after);
        assert_eq!(
            after.len(),
            1,
            "a document that saved perfectly spent the run's warning",
        );

        // And two failures in one drain leave one dialog and one spent latch,
        // so the one that waited can still be shown later.
        let mut both = Autosave {
            marks_dir: Some(scratch("latches-sessions-3")),
            ..Autosave::default()
        };
        let mut drained = Vec::new();
        both.note(failed(), &mut drained);
        both.note(Report::NoWriter, &mut drained);
        assert_eq!(
            drained.len(),
            1,
            "two dialogs came out of one drain, and `collect` shows one: {drained:?}",
        );
        assert!(
            !*both.latch(Latch::Writer),
            "the report `collect` would have dropped burned its latch anyway",
        );

        for dir in [
            "latches-sessions",
            "latches-sessions-2",
            "latches-sessions-3",
        ] {
            let _ = std::fs::remove_dir_all(
                std::env::temp_dir().join(format!("umber-autosave-{dir}-{}", std::process::id())),
            );
        }
    }

    /// A machine that will not give Umber a thread is told about too.
    ///
    /// The third way into "there is no writer", and the one the disconnect
    /// reading cannot cover: with no thread there is no channel, so `poll` has
    /// nothing to read a `Disconnected` off. It was silent before and it is
    /// **newly reachable** because of the respawn — a writer that dies clears
    /// `tx` precisely so `writer` runs again, and that call is the one that can
    /// fail. Left alone it would make `Report::NoWriter`'s own sentence, which
    /// promises Umber will try again, the thing that turns out to be false.
    ///
    /// **What this covers and what it does not**, said out loud because a
    /// thread failure cannot be produced on demand. It drives the flag's whole
    /// consequence and it cannot see the spawn arm *setting* the flag. What
    /// covers that is structure rather than a test: the arm calls
    /// [`Autosave::lose_writer`], the same function the disconnect calls and
    /// `an_autosave_whose_writer_vanished_says_so_and_starts_another` drives,
    /// so the untested part is a call and not a second copy of the body.
    /// Deleting the call is still a mutation nothing here fails on.
    #[test]
    fn an_autosave_that_cannot_start_a_writer_says_so_too() {
        let mut autosave = Autosave {
            marks_dir: Some(scratch("nowriter-sessions")),
            ..Autosave::default()
        };
        // Exactly what `writer`'s `Err` arm leaves behind: no channel either
        // side, and a run nobody has been told about.
        autosave.lost = true;

        let reports = autosave.poll();
        let said: Vec<Notice> = reports.iter().filter_map(Report::notice).collect();
        assert_eq!(
            said.len(),
            1,
            "a writer that never started said nothing: {reports:?}",
        );
        // The sentence has to be true of a thread that never ran as well as of
        // one that died, which is why it says "may not have been written"
        // rather than naming a copy or claiming anything stopped.
        assert!(
            said[0]
                .lines
                .iter()
                .any(|l| l.contains("may not have been")),
            "the notice overstates what is known: {:?}",
            said[0],
        );
        // Once per run, like every other failure here — and asked by raising it
        // *again*, because a second `poll` over a cleared flag would answer
        // empty whatever the latch did.
        autosave.lost = true;
        assert!(
            autosave.poll().is_empty(),
            "the artist would be interrupted again with nothing new to say",
        );

        let _ = std::fs::remove_dir_all(std::env::temp_dir().join(format!(
            "umber-autosave-nowriter-sessions-{}",
            std::process::id()
        )));
    }

    /// **One archive still reaches two places, and this is what now says so.**
    ///
    /// It used to be free: both destinations were `write_encoded` calls over
    /// one `Vec<u8>`, so they could not differ. The archive is streamed into
    /// the internal copy now and the painter's file is a copy of that finished
    /// file, so "the same archive" is a property of `copy_archive` rather than
    /// of a shared buffer — and the failure it guards against is the one nobody
    /// would look for: two encodes of the same document, differing in whatever
    /// a second pass over the source happened to change.
    #[test]
    fn both_copies_of_one_autosave_are_the_same_bytes() {
        let internal = scratch("same-internal");
        let documents = scratch("same-documents");
        let theirs = documents.join("both.ora");

        let mut doc = candidate(Session::default().active_id(), "both.ora");
        doc.path = Some(theirs.clone());
        doc.size = UVec2::ONE;
        let ours = internal.join("both-6666666666666666.ora");

        let reports = run_one_pixel(doc, Some(ours.clone()), None);
        assert!(
            reports.iter().all(|r| !matches!(r, Report::Failed { .. })),
            "{reports:?}"
        );
        assert_eq!(
            std::fs::read(&ours).expect("the internal copy"),
            std::fs::read(&theirs).expect("the painter's file"),
            "the two destinations of one autosave hold different archives"
        );

        let _ = std::fs::remove_dir_all(&internal);
        let _ = std::fs::remove_dir_all(&documents);
    }

    /// A capture that was given up on leaves nothing behind for the next one.
    ///
    /// The slices are encoded on the writer thread as they arrive, so between
    /// captures that thread is holding state — and a capture can end two ways:
    /// [`Autosave::finish`], which consumes it, and [`Autosave::abandon`], which
    /// is a resize, a close or an explicit Save. Missing the second half leaves
    /// one capture's images standing while the next fills in around them, and
    /// the sharp end of that is `Encoded::failed`: a slice that would not encode
    /// refuses the *whole* document, so a good document would be refused
    /// afterwards for a reason belonging to one nobody kept.
    ///
    /// **What this can and cannot discriminate, said rather than implied.**
    /// Both `abandon` and `begin` clear the writer, so it fails only when both
    /// are taken away — it cannot single out either. That is deliberate rather
    /// than a gap in the fixture: `begin`'s clear is what makes the invariant
    /// *local*, so a third way of ending a capture cannot leak, and `abandon`'s
    /// is what makes the release *prompt* — without it an abandoned capture's
    /// PNGs stand until the next one begins, which is five minutes, or for ever
    /// if the document was closed. **The promptness is covered by nothing**,
    /// because the state lives in the thread and nothing here can see it.
    ///
    /// It drives the real writer, because the accumulator it is about is that
    /// thread's own.
    #[test]
    fn a_capture_given_up_on_leaves_nothing_behind_for_the_next() {
        let internal = scratch("abandon-internal");
        let session = session_of(1);
        let id = session.active_id();

        let mut autosave = Autosave {
            interval: Duration::ZERO,
            expiry: None,
            // Never the real one: a test must not write a marker into somebody's
            // data folder, where their next start of Umber would find it.
            marks_dir: Some(scratch("abandon-sessions")),
            ..Autosave::default()
        };
        autosave.next_due(Instant::now(), true, &session);
        let ours = internal.join("Untitled 1-3333333333333333.ora");
        autosave.docs.get_mut(&id).expect("a record").internal = Some(ours.clone());

        let mut doc = candidate(id, "Untitled 1");
        doc.size = UVec2::ONE;

        // A capture that comes home with a slice the encoder refuses — a
        // wrong-sized buffer is the reachable shape of it — and is then given
        // up on rather than finished.
        autosave.begin(doc.clone());
        autosave.note_slice(umber_render::CaptureSlice {
            index: 0,
            size: UVec2::splat(4),
            pixels: vec![0; 7],
        });
        autosave.abandon();

        // And a perfectly ordinary one behind it.
        autosave.begin(doc);
        autosave.note_slice(umber_render::CaptureSlice {
            index: 0,
            size: UVec2::ONE,
            pixels: vec![200, 40, 40, 255],
        });
        autosave.finish(
            DocumentCapture {
                size: UVec2::ONE,
                merged: vec![200, 40, 40, 255],
            },
            Instant::now(),
        );

        let mut reports = Vec::new();
        for _ in 0..4000 {
            reports.extend(autosave.poll());
            if !reports.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            reports.iter().all(|r| !matches!(r, Report::Failed { .. })),
            "a document was refused for a reason belonging to a capture nobody kept: {reports:?}"
        );
        assert!(
            reports.iter().any(|r| matches!(r, Report::Written { .. })),
            "nothing was written at all: {reports:?}"
        );
        assert!(ours.exists(), "the internal copy was never written");

        let _ = std::fs::remove_dir_all(&internal);
    }

    /// Every slice lands on the layer it came off, mask and all.
    ///
    /// **What a byte comparison cannot see is the *mapping*.** The slices are
    /// encoded as they come home — bottom of the stack upwards, then every mask
    /// — and the archive is written top first with each mask beside its own
    /// layer, so `Candidate::pixel_index` and `mask_index` are the only thing
    /// standing between a document and one written with its layers shifted or a
    /// coverage plane put down as somebody's paint. An archive built with the
    /// wrong slice in each place is still a valid archive and still byte-stable;
    /// only reopening it and looking at the pixels can tell.
    ///
    /// `docformat`'s `an_archive_built_from_encoded_images_is_the_one_built_from_
    /// pixels` is the other half, and it is where "before and after" can be
    /// compared at all: both routes into `write_archive` exist in one build
    /// there, and neither does here.
    ///
    /// Three layers, **no two alike**, with the mask on the middle one — a
    /// fixture whose layers shared a colour would compare equal under a mix-up,
    /// which is the failure this exists for.
    ///
    /// **It goes through `Autosave::note_slice` rather than `Encoded::add`**,
    /// because that is where the capture's ordering is reconciled with the
    /// archive's: `Candidate::slots` reads every layer and *then* every mask, so
    /// `index >= layers` is the only thing deciding which of the two a slice is.
    /// Handing `Encoded::add` a flag worked out in the test would be the test
    /// restating the rule — demonstrated by mutation, since `>=` to `>` left all
    /// 806 tests green while that line was reached by nothing.
    #[test]
    fn every_encoded_slice_lands_on_the_layer_it_came_off() {
        let internal = scratch("mapping-internal");
        let size = UVec2::new(2, 1);
        let session = session_of(1);
        let id = session.active_id();
        let mut doc = candidate(id, "Untitled 1");
        doc.size = size;
        doc.layers = (0..3)
            .map(|i| LayerMeta {
                name: format!("Layer {i}"),
                slot: Some(i as u32),
                // The middle one, so a mask written against the wrong entry
                // lands somewhere a test can see rather than falling off an end.
                mask: (i == 1).then_some(9),
                ..doc.layers[0].clone()
            })
            .collect();

        // Opaque and distinct, so a straight-alpha round trip is exact and no
        // two layers can be told apart by luck. The mask reveals the left pixel
        // and hides the right, which is not symmetric either.
        let paint = |v: u8| vec![v, 0, 255 - v, 255, 255 - v, v, 0, 255];
        let coverage = vec![255, 255, 255, 255, 0, 0, 0, 255];

        let mut autosave = Autosave {
            interval: Duration::ZERO,
            expiry: None,
            // Never the real one: a marker left in somebody's data folder would
            // be found by their next start of Umber.
            marks_dir: Some(scratch("mapping-sessions")),
            ..Autosave::default()
        };
        autosave.next_due(Instant::now(), true, &session);
        let ours = internal.join("mapping-1212121212121212.ora");
        autosave.docs.get_mut(&id).expect("a record").internal = Some(ours.clone());

        // In the order the capture hands them over: every layer, bottom first,
        // and then every mask. Which of the four is the mask is `note_slice`'s
        // answer and not this test's.
        autosave.begin(doc);
        for i in 0..3usize {
            autosave.note_slice(umber_render::CaptureSlice {
                index: i,
                size,
                pixels: paint(40 + 60 * i as u8),
            });
        }
        autosave.note_slice(umber_render::CaptureSlice {
            index: 3,
            size,
            pixels: coverage.clone(),
        });
        autosave.finish(
            DocumentCapture {
                size,
                merged: paint(200),
            },
            Instant::now(),
        );

        let mut reports = Vec::new();
        for _ in 0..4000 {
            reports.extend(autosave.poll());
            if !reports.is_empty() {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            reports.iter().all(|r| !matches!(r, Report::Failed { .. })),
            "{reports:?}"
        );

        let back = umber_core::docimport::import(&ours).expect("reopen the copy");
        assert_eq!(back.layers.len(), 3, "the stack changed shape");
        for (i, layer) in back.layers.iter().enumerate() {
            let want = paint(40 + 60 * i as u8);
            let got: Vec<u8> = layer
                .pixels
                .iter()
                .flat_map(|piece| piece.bytes.clone())
                .collect();
            assert_eq!(got, want, "layer {i} came back with another layer's pixels");
            let mask = layer.mask.as_ref().map(|pieces| {
                pieces
                    .iter()
                    .flat_map(|piece| piece.bytes.clone())
                    .collect::<Vec<u8>>()
            });
            match i {
                1 => assert_eq!(
                    mask.as_deref(),
                    Some(coverage.as_slice()),
                    "the mask did not land on the layer it belongs to"
                ),
                _ => assert!(mask.is_none(), "layer {i} came back wearing a mask"),
            }
        }

        let _ = std::fs::remove_dir_all(&internal);
    }

    /// **An autosave that wrote nothing reports nothing written.**
    ///
    /// `Report::Written` is a claim that a file exists, and `app.rs` spends it:
    /// it hands the internal copy's *chosen* path to `crash::note_autosave`, so
    /// a `Written` after a total failure puts a file in the next crash box that
    /// was never written, at a revision it never held.
    ///
    /// It used to be free. An encode that failed returned before either
    /// destination was reached, so a `Written` could only follow bytes that had
    /// been built — and streaming moved the encode *inside* the two writes, at
    /// which point every encode-class failure fell through to an unconditional
    /// one. Nothing else in this module could see that: every other test here
    /// has at least one destination succeed.
    ///
    /// Driven through a capture that came home a slice short, because that is
    /// the failure the artist can actually meet — the readback giving up is a
    /// runtime event, where a canvas of the wrong size or a stack too deep are
    /// not reachable from a running editor.
    #[test]
    fn an_autosave_that_wrote_nothing_claims_nothing() {
        let blocked = scratch("nothing-internal");
        let wall = blocked.join("wall");
        std::fs::write(&wall, b"not a directory").expect("write");
        let ours = wall.join("copies").join("nothing-1111111111111111.ora");

        let mut doc = candidate(Session::default().active_id(), "Untitled 1");
        doc.size = UVec2::ONE;
        // No path, so the painter's own file is not a destination either: the
        // internal copy is the only one, and it cannot be created.
        doc.path = None;

        let reports = run_one_pixel(doc, Some(ours), None);

        assert!(
            reports.iter().any(|r| matches!(r, Report::Failed { .. })),
            "the failure was not reported at all: {reports:?}"
        );
        assert!(
            !reports.iter().any(|r| matches!(r, Report::Written { .. })),
            "nothing reached the disk and the autosave said it had: {reports:?}"
        );

        // And the same when the *encode* is what fails, which is the case
        // streaming moved inside the write. A capture one slice short of the
        // stack is what a readback that gave up leaves behind.
        let internal = scratch("nothing-short");
        let mut doc = candidate(Session::default().active_id(), "Untitled 1");
        doc.size = UVec2::ONE;
        doc.path = None;
        let short = DocumentCapture {
            size: UVec2::ONE,
            merged: vec![200, 40, 40, 255],
        };
        let reports = run_task(
            Task {
                doc,
                internal: Some(internal.join("short-2222222222222222.ora")),
                pixels: short,
                expiry: None,
            },
            // Nothing encoded at all, which is what a capture that gave up
            // before its first slice leaves behind.
            &Encoded::default(),
        );
        assert!(
            reports.iter().any(|r| matches!(r, Report::Failed { .. })),
            "a capture missing a slice was written as a blank layer: {reports:?}"
        );
        assert!(
            !reports.iter().any(|r| matches!(r, Report::Written { .. })),
            "an encode that failed still reported a file: {reports:?}"
        );

        let _ = std::fs::remove_dir_all(&blocked);
        let _ = std::fs::remove_dir_all(&internal);
    }

    /// A failed internal copy still leaves the painter's own file written.
    ///
    /// It used to be free for the same reason: the encode had already happened
    /// and the second `write_encoded` did not care that the first had failed.
    /// Now the painter's file is normally a *copy* of the internal one, so this
    /// is the path where there is nothing to copy from and the document has to
    /// be encoded a second time — and a source that could only be read once
    /// would have made that impossible, which is why `CaptureSource` borrows
    /// rather than takes.
    #[test]
    fn a_failed_internal_copy_still_writes_the_painters_own_file() {
        let blocked = scratch("blocked-internal");
        let documents = scratch("blocked-documents");
        let theirs = documents.join("rescued.ora");

        // A file where the internal copy wants a directory, so `create_dir_all`
        // refuses on every platform.
        let wall = blocked.join("wall");
        std::fs::write(&wall, b"not a directory").expect("write");
        let ours = wall.join("copies").join("rescued-4444444444444444.ora");

        let mut doc = candidate(Session::default().active_id(), "rescued.ora");
        doc.path = Some(theirs.clone());
        doc.size = UVec2::ONE;

        let reports = run_one_pixel(doc, Some(ours), None);

        assert!(
            reports.iter().any(|r| matches!(r, Report::Failed { .. })),
            "the internal copy failed silently: {reports:?}"
        );
        // **And it reaches the artist as a sentence**, not only as a variant.
        // The wording lives in `Report::notice` now, and nothing read the
        // `Failed` arm of it in either direction — so `Failed { .. } => None`
        // compiled, passed, and put every per-document autosave failure back to
        // being silent, which is the shipped defect this whole change is about.
        // Delivery of that sentence is `collect`'s, covered by
        // `a_writer_that_dies_reaches_the_artist_through_the_frame_loop`; these
        // two together are the rule.
        let said: Vec<Notice> = reports.iter().filter_map(Report::notice).collect();
        assert_eq!(
            said.len(),
            1,
            "a failure the artist never hears: {reports:?}"
        );
        assert!(
            said[0].title.contains("rescued.ora"),
            "the notice does not name the document that failed: {:?}",
            said[0],
        );
        assert!(
            said[0].lines.iter().any(|l| l.contains("File, Save")),
            "the notice leaves the artist nothing to do: {:?}",
            said[0],
        );
        assert!(
            matches!(
                reports.last(),
                Some(Report::Written {
                    wrote_user_file: true,
                    ..
                })
            ),
            "{reports:?}"
        );
        assert!(
            umber_core::docimport::import(&theirs).is_ok(),
            "the painter's own file was not written, or is not a document"
        );

        let _ = std::fs::remove_dir_all(&blocked);
        let _ = std::fs::remove_dir_all(&documents);
    }

    /// **The autosave writes the registration marks, as Save does.**
    ///
    /// `SaveDocument::marks` has no default to fall back on, so forgetting it
    /// does not compile, but writing `false` there does: the marks would then
    /// come off the file five minutes after Save put them on. Measured through
    /// the file the autosave wrote rather than by reading the literal.
    #[test]
    fn an_autosave_keeps_the_registration_marks() {
        let internal = scratch("marks-internal");
        let mut doc = candidate(Session::default().active_id(), "Untitled 1");
        doc.size = UVec2::ONE;
        doc.marks = Some(9.0);
        let ours = internal.join("Untitled 1-7777777777777778.ora");

        let reports = run_one_pixel(doc, Some(ours.clone()), None);
        assert!(
            reports.iter().all(|r| !matches!(r, Report::Failed { .. })),
            "{reports:?}"
        );

        let back = umber_core::docimport::import(&ours).expect("reopen the copy");
        assert!(back.document().marks, "an autosave dropped the marks");
        assert_eq!(
            back.document().mark_mm,
            9.0,
            "an autosave dropped the mark length"
        );

        let _ = std::fs::remove_dir_all(&internal);
    }

    /// **The autosave writes a layer's effects, and both writers had to be
    /// wired in the same change.**
    ///
    /// `app.rs`'s Save and this are the two places a `SaveLayer` is built, and
    /// both take it through `..SaveLayer::new(…)` — which *defaults*
    /// `effects` to empty. So dropping the field from either still compiles,
    /// and the failure is silent: a document opens with its effects and is
    /// written back without them. Wiring only Save would have been worse than
    /// wiring neither, because then survival would depend on which path last
    /// touched the file — Save keeping them and the autosave stripping them
    /// five minutes later, unattended, which is not a rule an artist can
    /// learn. Hence a runtime guard on each; this is the autosave's.
    #[test]
    fn the_autosave_writes_the_effects_the_snapshot_was_taken_with() {
        let internal = scratch("effects-internal");
        let mut doc = candidate(Session::default().active_id(), "Untitled 1");
        doc.size = UVec2::ONE;
        doc.layers[0].effects = vec![Effect::drop_shadow(), Effect::outline()];
        let ours = internal.join("Untitled 1-7777777777777777.ora");

        let reports = run_one_pixel(doc, Some(ours.clone()), None);
        assert!(
            reports.iter().all(|r| !matches!(r, Report::Failed { .. })),
            "{reports:?}"
        );

        let back = umber_core::docimport::import(&ours).expect("reopen the copy");
        assert_eq!(
            back.layers[0].effects,
            vec![Effect::drop_shadow(), Effect::outline()],
            "an autosave dropped the layer's effects"
        );

        let _ = std::fs::remove_dir_all(&internal);
    }

    /// **The effects come off the snapshot, taken when the capture began.**
    ///
    /// The readback spans frames and the encode spans a thread, so anything
    /// read at write time can have moved since the pixels did. Names are
    /// snapshotted for exactly this reason and effects join them — a shadow
    /// dialled or switched off during the readback would otherwise produce a
    /// file whose parameters and whose pixels came from different moments.
    ///
    /// Effects are the tempting exception, because they are derived from
    /// nothing the capture reads: taking them later would cost nothing and be
    /// wrong anyway. That is what this pins.
    #[test]
    fn effects_are_snapshotted_when_the_capture_begins_not_when_it_is_written() {
        let mut editor = Editor::default();
        let id = editor.session.active_id();
        assert!(editor.layers.set_effect(0, Effect::drop_shadow()));

        let taken = snapshot(&editor, id).expect("the tab is open");
        assert_eq!(taken.layers[0].effects, vec![Effect::drop_shadow()]);

        // What an artist may do while the readback is still running.
        let louder = Effect {
            distance: 99.0,
            ..Effect::drop_shadow()
        };
        assert!(editor.layers.set_effect(0, louder));
        assert!(editor.layers.set_effect(0, Effect::outline()));

        assert_eq!(
            taken.layers[0].effects,
            vec![Effect::drop_shadow()],
            "the snapshot followed the document instead of holding its instant"
        );
    }

    /// A text record for a layer of the fixture above.
    fn a_record(caption: &str) -> TextObject {
        use umber_core::text::{Align, TextBlock};
        use umber_core::textobj::{Placement, TextFace};
        TextObject::new(
            TextBlock {
                text: caption.to_string(),
                size: 48.0,
                line_spacing: 1.2,
                tracking: 0.0,
                align: Align::Left,
            },
            TextFace {
                family: "Archivo".into(),
                style: "Regular".into(),
                postscript: String::new(),
            },
            umber_core::Color::from_srgb_u8(20, 20, 20, 255),
            Placement::identity(umber_core::PixelRect {
                x: 0,
                y: 0,
                width: 1,
                height: 1,
            }),
        )
    }

    /// **The autosave writes a layer's text record, and both writers had to be
    /// wired in the same change** — the text twin of
    /// `the_autosave_writes_the_effects_the_snapshot_was_taken_with`, and worse
    /// in one respect.
    ///
    /// `SaveLayer::text` defaults to `None`, so a writer that does not name it
    /// writes a text layer back as plain paint. Nothing reports that: a record
    /// that was never offered is not one that failed to be written, and
    /// `umber-text` deliberately did not raise `umber-version`, so the file that
    /// comes out is one every build reads happily with a caption that can no
    /// longer be set again. Wiring Save alone would have been worse than wiring
    /// neither, because then survival would depend on which of the two last
    /// touched the file — losing something every five minutes is a bug somebody
    /// reports, losing it sometimes is one they doubt themselves over.
    #[test]
    fn the_autosave_writes_the_text_the_snapshot_was_taken_with() {
        let internal = scratch("text-internal");
        let mut doc = candidate(Session::default().active_id(), "Untitled 1");
        doc.size = UVec2::ONE;
        let record = a_record("A caption");
        doc.layers[0].text = Some(Box::new(record.clone()));
        let ours = internal.join("Untitled 1-7777777777777778.ora");

        let reports = run_one_pixel(doc, Some(ours.clone()), None);
        assert!(
            reports.iter().all(|r| !matches!(r, Report::Failed { .. })),
            "{reports:?}"
        );

        let back = umber_core::docimport::import(&ours).expect("reopen the copy");
        assert_eq!(
            back.layers[0].text.as_deref(),
            Some(&record),
            "an autosave wrote a text layer back as plain paint"
        );

        let _ = std::fs::remove_dir_all(&internal);
    }

    /// **The record comes off the snapshot, taken when the capture began** —
    /// the text twin of `effects_are_snapshotted_when_the_capture_begins_not_
    /// when_it_is_written`, and the case where reading late is not merely
    /// inconsistent but undetectable.
    ///
    /// `docformat` fingerprints the record against the layer image *it* is
    /// writing. So a caption re-set while the readback was crossing frames
    /// would be written beside the older pixels with a fingerprint that agrees
    /// with them, and the guard that exists to catch a record describing pixels
    /// it did not make would pass. Reopening would then re-render the newer text
    /// over the older picture with nothing anywhere to say so.
    #[test]
    fn text_is_snapshotted_when_the_capture_begins_not_when_it_is_written() {
        let mut editor = Editor::default();
        let id = editor.session.active_id();
        assert!(editor.layers.set_text(0, a_record("As it was")));

        let taken = snapshot(&editor, id).expect("the tab is open");
        assert_eq!(
            taken.layers[0].text.as_deref(),
            Some(&a_record("As it was"))
        );

        // What an artist may do while the readback is still running.
        assert!(editor.layers.set_text(0, a_record("Set again")));
        assert!(editor.layers.take_text(0).is_some());

        assert_eq!(
            taken.layers[0].text.as_deref(),
            Some(&a_record("As it was")),
            "the snapshot followed the document instead of holding its instant"
        );
    }

    /// A vector record for a layer of the fixture above.
    fn some_paths() -> umber_core::VectorObject {
        umber_core::VectorObject::empty()
            .appended(vec![umber_core::Path {
                role: umber_core::PathRole::Plot,
                closed: true,
                nodes: vec![
                    umber_core::Node::corner(glam::Vec2::new(0.0, 0.0)),
                    umber_core::Node::corner(glam::Vec2::new(30.0, 4.0)),
                    umber_core::Node::corner(glam::Vec2::new(12.0, 20.0)),
                ],
                ink: None,
            }])
            .expect("a small record is legal")
    }

    /// **The autosave writes a layer's paths, as a save does**, the vector twin
    /// of `the_autosave_writes_the_text_the_snapshot_was_taken_with` and wired
    /// in the same change for the same reason.
    ///
    /// `SaveLayer::vector` defaults to `None`, so a writer that does not name it
    /// writes a vector layer back as an ordinary one: every pixel intact, the
    /// paths gone, nothing said. The count in `app.rs` cannot see this one,
    /// because `autosave.rs` names the field on `LayerMeta` and in `snapshot` as
    /// well; this is the guard that reads what came out of the file.
    #[test]
    fn an_autosave_writes_the_paths_a_save_does() {
        let internal = scratch("vector-internal");
        let mut doc = candidate(Session::default().active_id(), "Untitled 1");
        doc.size = UVec2::ONE;
        let record = some_paths();
        doc.layers[0].vector = Some(Box::new(record.clone()));
        let ours = internal.join("Untitled 1-7777777777777779.ora");

        let reports = run_one_pixel(doc, Some(ours.clone()), None);
        assert!(
            reports.iter().all(|r| !matches!(r, Report::Failed { .. })),
            "{reports:?}"
        );

        let back = umber_core::docimport::import(&ours).expect("reopen the copy");
        assert_eq!(
            back.layers[0].vector.as_deref(),
            Some(&record),
            "an autosave wrote a vector layer back as an ordinary one"
        );

        let _ = std::fs::remove_dir_all(&internal);
    }

    /// The snapshot holds the paths as they were when the capture began, so an
    /// edit made while the readback crosses frames is not written beside pixels
    /// it did not describe.
    #[test]
    fn paths_are_snapshotted_when_the_capture_begins_not_when_it_is_written() {
        let mut editor = Editor::default();
        let id = editor.session.active_id();
        let at = editor
            .layers
            .add_vector_layer("Paths", some_paths())
            .expect("room");

        let taken = snapshot(&editor, id).expect("the tab is open");
        assert_eq!(taken.layers[at].vector.as_deref(), Some(&some_paths()));
        assert!(
            taken.layers[0].vector.is_none(),
            "and a plain layer has none"
        );

        let moved = some_paths().translated(glam::Vec2::new(9.0, 9.0));
        editor.layers.set_vector(at, moved).expect("allowed");
        assert_eq!(
            taken.layers[at].vector.as_deref(),
            Some(&some_paths()),
            "the snapshot followed the document instead of holding its instant"
        );
    }

    #[test]
    fn a_never_saved_document_goes_only_to_the_internal_copy() {
        // There is nowhere else it could go. Umber has not been told where the
        // painter wants it, and putting a file in their documents folder
        // uninvited is not an answer.
        let internal = scratch("untitled-internal");
        let mut doc = candidate(Session::default().active_id(), "Untitled 1");
        doc.size = UVec2::ONE;
        let ours = internal.join("Untitled 1-6666666666666666.ora");

        let reports = run_one_pixel(doc, Some(ours.clone()), None);

        assert!(matches!(
            reports.last(),
            Some(Report::Written {
                wrote_user_file: false,
                ..
            })
        ));
        assert!(umber_core::docimport::import(&ours).is_ok());

        let _ = std::fs::remove_dir_all(&internal);
    }

    #[test]
    fn expiry_after_a_write_takes_the_old_copies_and_leaves_the_painters_file() {
        // The whole feature end to end, in the shape that would hurt: an old
        // document of the painter's sitting in their own folder, an old
        // internal copy of it, and an autosave that runs the expiry sweep.
        let internal = scratch("e2e-internal");
        let documents = scratch("e2e-documents");

        let theirs = documents.join("hands.ora");
        touch(&theirs, Duration::from_secs(400 * 24 * 3600));
        let stale = internal.join("something-old-7777777777777777.ora");
        touch(&stale, Duration::from_secs(400 * 24 * 3600));

        let mut doc = candidate(Session::default().active_id(), "hands.ora");
        doc.path = Some(theirs.clone());
        doc.size = UVec2::ONE;

        let reports = run_one_pixel(
            doc,
            Some(internal.join("hands-8888888888888888.ora")),
            Some(Duration::from_secs(30 * 24 * 3600)),
        );

        assert!(matches!(
            reports.last(),
            Some(Report::Written { expired: 1, .. })
        ));
        assert!(!stale.exists(), "the old internal copy should have gone");
        assert!(
            theirs.exists(),
            "expiry reached a file the painter chose the location of"
        );
        // And it is the *new* document, not the ancient one that was there.
        assert!(umber_core::docimport::import(&theirs).is_ok());

        let _ = std::fs::remove_dir_all(&internal);
        let _ = std::fs::remove_dir_all(&documents);
    }

    /// **Expiry still runs when the write failed, which is the run where it
    /// matters most.**
    ///
    /// The sweep and `Report::Written` answer different questions — one is about
    /// copies that are already old, the other about whether *this* write landed
    /// — and gating the first on the second is the shape a `return` invites.
    /// It went in that way: the gate that stops an autosave claiming a file it
    /// never wrote was put above the sweep, so an autosave that had begun
    /// failing stopped expiring anything until the next launch. That is exactly
    /// backwards, because the reason both destinations fail is usually a full
    /// disk, and expiry is what might give the next attempt room.
    ///
    /// Nothing else here can see it: every other test in this module has at
    /// least one destination succeed, so the sweep runs either way.
    #[test]
    fn an_autosave_that_could_not_write_still_expires_what_is_old() {
        let internal = scratch("expire-anyway");
        let stale = internal.join("something-old-9999999999999999.ora");
        touch(&stale, Duration::from_secs(400 * 24 * 3600));

        // A *directory* where the copy wants to be: the parent exists, so the
        // sweep can reach it, and the rename onto it fails, so nothing lands.
        // A path that could not be created at all would take the parent with
        // it and there would be nothing to sweep.
        let blocked = internal.join("blocked-1212121212121212.ora");
        std::fs::create_dir_all(&blocked).expect("a directory in the way");

        let mut doc = candidate(Session::default().active_id(), "Untitled 1");
        doc.size = UVec2::ONE;
        doc.path = None;

        let reports = run_one_pixel(
            doc,
            Some(blocked),
            Some(Duration::from_secs(30 * 24 * 3600)),
        );

        assert!(
            reports.iter().any(|r| matches!(r, Report::Failed { .. })),
            "the fixture stopped failing to write: {reports:?}"
        );
        assert!(
            !reports.iter().any(|r| matches!(r, Report::Written { .. })),
            "nothing landed and the autosave said it had: {reports:?}"
        );
        assert!(
            !stale.exists(),
            "a failed autosave stopped expiring old copies"
        );

        let _ = std::fs::remove_dir_all(&internal);
    }

    /// **The one that would cost somebody a painting.** A document recovered
    /// out of a copy carries the file the painter chose, so that Save writes
    /// where they expect — and the timer must not, because they may have opened
    /// the copy only to look at it. Five minutes later, unasked, with no undo
    /// history in the copy to step back through, is the worst shape this could
    /// take.
    #[test]
    fn a_recovered_document_is_not_written_back_to_the_file_it_names() {
        let internal = scratch("recovered-internal");
        let documents = scratch("recovered-documents");
        let theirs = documents.join("hands.ora");
        std::fs::write(&theirs, b"what the painter has").expect("write");

        let mut doc = candidate(Session::default().active_id(), "hands.ora");
        doc.path = Some(theirs.clone());
        doc.write_own_file = false;
        doc.size = UVec2::ONE;
        let ours = internal.join("hands-5555555555555555.ora");

        let reports = run_one_pixel(doc, Some(ours.clone()), None);

        assert!(
            reports.iter().all(|r| !matches!(r, Report::Failed { .. })),
            "{reports:?}",
        );
        assert!(
            matches!(
                reports.last(),
                Some(Report::Written {
                    wrote_user_file: false,
                    ..
                })
            ),
            "{reports:?}",
        );
        assert_eq!(
            std::fs::read(&theirs).expect("read"),
            b"what the painter has",
            "an autosave replaced a file nobody had saved this document to",
        );
        // And the copy is still written, so nothing is lost by holding back.
        assert!(umber_core::docimport::import(&ours).is_ok());

        let _ = std::fs::remove_dir_all(&internal);
        let _ = std::fs::remove_dir_all(&documents);
    }

    #[test]
    fn a_capture_of_the_wrong_size_is_refused_rather_than_written_sheared() {
        // Cannot happen — a resize cancels the capture on both sides — and a
        // file whose layers were two different sizes would be silently wrong,
        // which is not a failure to leave to "cannot happen".
        let internal = scratch("sheared");
        let mut doc = candidate(Session::default().active_id(), "Untitled 1");
        doc.size = UVec2::splat(4);

        let reports = run_one_pixel(doc, Some(internal.join("u-9999999999999999.ora")), None);
        assert!(
            matches!(reports.as_slice(), [Report::Failed { .. }]),
            "{reports:?}",
        );
        assert!(std::fs::read_dir(&internal).into_iter().flatten().count() == 0);

        let _ = std::fs::remove_dir_all(&internal);
    }

    /// One document, one real renderer, and the autosave pointed at scratch
    /// directories and due immediately.
    ///
    /// Shared by the two frame-loop tests below rather than written out twice:
    /// it is forty lines of GPU and directory bookkeeping and none of it is
    /// what either test is about.
    struct FrameLoop {
        editor: Editor,
        canvases: HashMap<DocId, CanvasRenderer>,
        id: DocId,
        documents: PathBuf,
        internal: PathBuf,
        /// The painter's own file.
        theirs: PathBuf,
        /// The internal copy.
        ours: PathBuf,
    }

    impl FrameLoop {
        /// `tag` keeps two of these out of each other's scratch directories.
        fn new(gpu: &Gpu, tag: &str) -> Self {
            let documents = scratch(&format!("{tag}-documents"));
            let internal = scratch(&format!("{tag}-internal"));
            let theirs = documents.join("hands.ora");
            let ours = internal.join("hands-aaaabbbbccccdddd.ora");

            let mut editor = Editor::default();
            editor.doc = umber_core::Document::new(8, 8);
            // **Two layers, and that is not decoration.** A guard about which
            // layer a slice lands on can say nothing on a stack of one: every
            // index is zero, so every wrong index is the right one and a
            // `disturb` that marked `stale[0]` whatever it was handed would pass
            // everything here. See
            // `an_edit_during_a_capture_is_never_written_as_two_instants`.
            editor.layers.add().expect("a second layer");
            // A document that has a file and has been painted on since — the
            // case where an autosave writes both destinations.
            editor.session.mark_saved(theirs.clone());
            editor.session.mark_modified();

            let id = editor.session.active_id();
            let mut canvas = CanvasRenderer::new(
                &gpu.device,
                &gpu.queue,
                editor.doc.size,
                wgpu::TextureFormat::Rgba8Unorm,
                editor.layers.slot_capacity_needed(),
            );
            let mut enc = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            canvas.clear_all_layers(&gpu.queue);
            canvas.clear_stroke(&gpu.device, &mut enc);
            gpu.queue.submit(Some(enc.finish()));
            let canvases = HashMap::from([(id, canvas)]);

            // Due immediately, and pointed at a scratch directory rather than
            // at the real one — a test must not write into somebody's data
            // folder.
            editor.autosave.interval = Duration::ZERO;
            editor.autosave.expiry = None;
            // Same rule for the session marker, and it matters more: a marker
            // left in the real directory would be found by this machine's next
            // start of Umber and offered to somebody as a document to recover.
            editor.autosave.marks_dir = Some(scratch(&format!("{tag}-sessions")));
            editor
                .autosave
                .next_due(Instant::now(), true, &editor.session);
            editor
                .autosave
                .docs
                .get_mut(&id)
                .expect("a record")
                .internal = Some(ours.clone());

            Self {
                editor,
                canvases,
                id,
                documents,
                internal,
                theirs,
                ours,
            }
        }

        /// One frame, exactly as `app.rs` spends it: record, submit, collect.
        fn frame(&mut self, gpu: &Gpu, quiet: bool) -> Option<Notice> {
            let mut enc = gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
            drive(&mut self.editor, gpu, &mut self.canvases, &mut enc, quiet);
            gpu.queue.submit(Some(enc.finish()));
            collect(&mut self.editor, gpu, &mut self.canvases)
        }

        /// Both files down and the tab's dot off.
        ///
        /// The dot as well as the files, because the writing happens on a
        /// thread and the dot comes off when its report is *collected* — so
        /// stopping the moment both files appear can leave one frame's worth of
        /// bookkeeping undone and fail an assertion the application would never
        /// fail, since it collects on every frame.
        fn settled(&self) -> bool {
            self.theirs.exists() && self.ours.exists() && !self.editor.session.active_tab().modified
        }

        /// Spend frames until the document has been written, or give up.
        fn run_until_written(&mut self, gpu: &Gpu) {
            for _ in 0..2000 {
                let notice = self.frame(gpu, true);
                assert!(notice.is_none(), "{:?}", notice.map(|n| n.lines));
                if self.settled() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    impl Drop for FrameLoop {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.documents);
            let _ = std::fs::remove_dir_all(&self.internal);
        }
    }

    /// The whole feature through the frame loop, on a real device.
    ///
    /// Every part of this is tested on its own — the capture against the
    /// blocking readback in `umber-render`, the scheduler above, the writing
    /// below. What is left is the wiring in [`drive`] and [`collect`], and it
    /// is exactly the seam where a mistake means "autosave silently never
    /// fires", which no unit test would notice.
    ///
    /// Skips rather than fails with no adapter, like the GPU tests.
    #[test]
    fn a_frame_loop_writes_the_document_out_by_itself() {
        // Shared with every other test here that wants a device, and held for
        // the length of this one. Two of them each building their own crashed
        // the binary on the way out on ARM64 Windows — see `crate::gputest`.
        let Some((gpu, _serial)) = crate::gputest::lock() else {
            eprintln!("no GPU adapter available; skipping");
            return;
        };
        let mut loops = FrameLoop::new(gpu, "loop");

        // A stroke in progress must hold everything back, however overdue it
        // is. This is the guarantee the whole schedule rests on.
        loops.frame(gpu, false);
        assert!(
            !loops.editor.autosave.capturing(),
            "an autosave started in the middle of a stroke"
        );

        loops.run_until_written(gpu);

        assert!(
            loops.theirs.exists(),
            "the document's own file was never written"
        );
        assert!(loops.ours.exists(), "the internal copy was never written");
        assert!(umber_core::docimport::import(&loops.theirs).is_ok());
        assert!(
            !loops.editor.session.active_tab().modified,
            "the tab's dot should come off once its own file has been written"
        );
    }

    /// A writer that dies reaches the artist, through the frame loop that
    /// actually delivers.
    ///
    /// **A guard on `Report::notice` is not a guard on `collect`**, which is the
    /// same failure `a_read_only_palette_cannot_be_changed_by_any_gesture`
    /// records one level along, and the split made it easy to hit: the wording
    /// moved into `Report::notice`, where it is driven, and the *delivery* is
    /// three lines in [`collect`] that nothing reached. Deleting them left the
    /// whole suite green while every autosave failure — this one and the
    /// pre-existing `Report::Failed` — went silent again. So this drives the
    /// real frame loop, exactly as `app.rs` spends a frame, and reads the
    /// `Notice` that comes back out of it.
    ///
    /// Skips rather than fails with no adapter, and holds `gputest::lock` for
    /// its whole length — see `crate::gputest`.
    #[test]
    fn a_writer_that_dies_reaches_the_artist_through_the_frame_loop() {
        let Some((gpu, _serial)) = crate::gputest::lock() else {
            eprintln!("no GPU adapter available; skipping");
            return;
        };
        let mut loops = FrameLoop::new(gpu, "vanished-loop");

        // A writer that has panicked, put where the frame loop will find it.
        // The same shape as the unit guard above: a real unwind is what drops
        // both ends without having sent.
        let (task_tx, task_rx) = mpsc::channel::<Job>();
        let (report_tx, report_rx) = mpsc::channel::<Report>();
        let dead = std::thread::Builder::new()
            .name("umber-autosave-test".to_owned())
            .spawn(move || {
                let _ends = (task_rx, report_tx);
                panic!("the autosave writer panicked part way through a document");
            })
            .expect("a writer thread");
        assert!(dead.join().is_err(), "the writer was supposed to panic");
        loops.editor.autosave.tx = Some(task_tx);
        loops.editor.autosave.rx = Some(report_rx);
        loops.editor.autosave.lost = false;

        // One ordinary frame is all it should take: `collect` polls on every
        // one of them.
        let notice = loops
            .frame(gpu, true)
            .expect("the frame loop said nothing about a writer that had gone");
        assert!(
            notice.title.contains("Autosave"),
            "the notice does not name what went wrong: {notice:?}",
        );
        assert!(
            notice.lines.iter().any(|l| l.contains("File, Save")),
            "the notice leaves the artist nothing to do: {notice:?}",
        );
    }

    /// A Save, a canvas flip or a resize part-way through a capture must not
    /// stop the document ever being autosaved again.
    ///
    /// [`interrupt`] marks the renderer's job abandoned and forgets it on the
    /// scheduler in the same breath — and the renderer deliberately does *not*
    /// free the job there, because a map may still be outstanding; see
    /// `cancel_capture`'s own documentation. Something has to keep asking until
    /// it settles, and for a long time nothing did: [`drive`] and [`collect`]
    /// reach a canvas only through `capturing_id`, which the abandon had just
    /// emptied. The job then stayed in flight for the life of the renderer,
    /// `capture_in_flight` stayed true, `begin_capture` refused every later
    /// autosave of that document, and **nothing on screen said so** — the
    /// painter believes their work is being written every five minutes and it
    /// is not.
    ///
    /// Driven rather than asserted about: the interruption is the real
    /// `interrupt`, and what is measured is whether a file appears afterwards.
    #[test]
    fn a_capture_interrupted_by_a_save_does_not_stop_the_next_autosave() {
        let Some((gpu, _serial)) = crate::gputest::lock() else {
            eprintln!("no GPU adapter available; skipping");
            return;
        };
        let mut loops = FrameLoop::new(gpu, "interrupted");

        // One frame starts a capture and cannot finish one: an 8-square
        // document is two steps, and every step needs a frame to record it and
        // another to collect it.
        loops.frame(gpu, true);
        assert!(
            loops.editor.autosave.capturing(),
            "there was no capture in flight to interrupt"
        );
        assert!(
            !loops.theirs.exists(),
            "the capture finished in one frame, so this interrupts nothing"
        );

        // Exactly what an explicit Save does, through the one function that
        // states the rule.
        let id = loops.id;
        interrupt(&mut loops.editor.autosave, Some(&mut loops.canvases), id);
        assert!(
            !loops.editor.autosave.capturing(),
            "the scheduler went on waiting for a capture it had given up on"
        );

        loops.run_until_written(gpu);

        assert!(
            loops.theirs.exists() && loops.ours.exists(),
            "the document was never autosaved again after one capture was \
             interrupted: the renderer's abandoned job was left in flight, so \
             `begin_capture` refused for the rest of the run",
        );
        assert!(umber_core::docimport::import(&loops.theirs).is_ok());
        assert!(
            !loops.editor.session.active_tab().modified,
            "the tab's dot should come off once its own file has been written"
        );
    }

    /// Interrupting **another** document must leave the capture in flight
    /// alone, and this is the one predicate `settle_capture` cannot back up.
    ///
    /// A live job is refused by the settler on purpose, so the way to
    /// reintroduce the stranded capture after that fix is to reach
    /// `Autosave::abandon` while the renderer's job is *not* marked — which is
    /// what a wrong id does. And the two genuinely differ in an ordinary
    /// session: `next_due` picks the first **modified** tab while
    /// `save_document`, `flip_canvas` and `apply_canvas` all pass the
    /// **active** one, so a Save of the document in front while a background
    /// tab is being captured is the common case rather than a contrived one.
    ///
    /// **The reading of `capturing_id` is what catches it, and the run to a
    /// written file is not** — said plainly rather than left to look like two
    /// assertions of equal weight. Once `collect` settles every canvas, a
    /// capture wrongly given up on is simply restarted a frame later and the
    /// file appears anyway, so the outcome cannot tell the two apart. What the
    /// second half is for is that nothing was *stranded* on the way through.
    /// Demonstrated by mutation: `capturing_id() != Some(id)` weakened to
    /// `capturing_id().is_none()` fails on the first assertion and would pass
    /// the second.
    #[test]
    fn an_interrupt_naming_another_document_leaves_the_capture_alone() {
        let Some((gpu, _serial)) = crate::gputest::lock() else {
            eprintln!("no GPU adapter available; skipping");
            return;
        };
        let mut loops = FrameLoop::new(gpu, "other-document");

        loops.frame(gpu, true);
        assert!(
            loops.editor.autosave.capturing(),
            "there was no capture in flight to leave alone"
        );

        // A document this session has never opened — the id `Session::open`
        // would have to mint many tabs to reach.
        let elsewhere = DocId::for_test(u64::MAX);
        assert_ne!(elsewhere, loops.id);
        interrupt(
            &mut loops.editor.autosave,
            Some(&mut loops.canvases),
            elsewhere,
        );
        assert_eq!(
            loops.editor.autosave.capturing_id(),
            Some(loops.id),
            "interrupting one document gave up on another's capture"
        );

        loops.run_until_written(gpu);
        assert!(
            loops.theirs.exists() && loops.ours.exists(),
            "the capture never finished: naming another document cancelled the \
             renderer's half of this one",
        );
        assert!(umber_core::docimport::import(&loops.theirs).is_ok());
    }

    /// Paint the whole of one slice a flat opaque colour, the way an undo does.
    ///
    /// Opaque so the file can be compared byte for byte: at an alpha of 255 the
    /// premultiplied bytes a layer texture holds and the straight-alpha bytes an
    /// ORA holds are the same four numbers, so nothing here rests on a promise
    /// about rounding. See CLAUDE.md, Testing.
    fn paint_slice(gpu: &Gpu, loops: &mut FrameLoop, slot: u32, colour: [u8; 4]) {
        let size = loops.editor.doc.size;
        let bytes: Vec<u8> = colour
            .iter()
            .copied()
            .cycle()
            .take(size.x as usize * size.y as usize * 4)
            .collect();
        let rect = umber_core::PixelRect {
            x: 0,
            y: 0,
            width: size.x,
            height: size.y,
        };
        loops
            .canvases
            .get_mut(&loops.id)
            .expect("a renderer")
            .write_layer_rect(&gpu.device, &gpu.queue, slot, rect, &bytes);
    }

    /// The one flat colour each layer of a written archive holds, bottom to top,
    /// and the one its flattened preview holds.
    ///
    /// Read out of the **file** rather than asserted about a flag, because what
    /// the bug produced was a perfectly valid archive holding two instants of
    /// one document. Every half comes from the same capture and they must
    /// therefore agree.
    fn colours_written(path: &Path) -> (Vec<[u8; 4]>, [u8; 4]) {
        let doc = umber_core::docimport::import(path).expect("the archive reads back");
        let layers = (0..doc.layers.len())
            .map(|index| {
                let bytes = layer_written(path, index);
                let first: [u8; 4] = bytes[..4].try_into().expect("four bytes");
                assert!(
                    bytes.as_chunks::<4>().0.iter().all(|p| *p == first),
                    "layer {index}'s fill was not flat, so this comparison says \
                     nothing",
                );
                first
            })
            .collect();
        let preview = umber_core::docimport::preview::from_path(path).expect("a preview");
        let merged: [u8; 4] = preview.rgba[..4].try_into().expect("four bytes");
        (layers, merged)
    }

    /// One layer of a written archive, bottom to top, straight-alpha sRGB.
    ///
    /// One piece, because `docformat` trims to what the layer covers and every
    /// fill here is opaque over the whole canvas.
    fn layer_written(path: &Path, index: usize) -> Vec<u8> {
        let doc = umber_core::docimport::import(path).expect("the archive reads back");
        doc.layers
            .get(index)
            .expect("the archive holds that layer")
            .pixels
            .first()
            .expect("the layer holds pixels")
            .bytes
            .clone()
    }

    /// The slice each of the fixture's two layers occupies, bottom first —
    /// which is also the order [`Candidate::slots`] puts them in, so index 0
    /// here is step 0 of the capture.
    fn fixture_slots(loops: &FrameLoop) -> [u32; 2] {
        let layers = loops.editor.layers.layers();
        [
            layers[0].slot().expect("the lower layer holds a slice"),
            layers[1].slot().expect("the upper layer holds a slice"),
        ]
    }

    /// An edit landing between two steps of a capture must not be written as a
    /// document that never existed.
    ///
    /// A capture reads the document a slice at a time over many frames — about
    /// ninety seconds on the reference 20000×5000 document — and every write
    /// goes through `touch_slot`, which used to tell the *thumbnail* of that
    /// slice and tell the capture nothing. So an undo, a "Clear layer", a mask
    /// fill, a text placement or an ordinary stroke commit landing inside a
    /// capture left the archive holding that layer as it was and the flattened
    /// preview as it now is. Neither half is damaged; together they are a
    /// document no instant of the session ever held, written silently, five
    /// minutes at a time.
    ///
    /// **The file is what is read**, not a flag: asserting that the capture
    /// noticed would only restate the rule the fix is written in. And the moment
    /// of the edit is taken from `capture_progress_for_test` rather than from a
    /// count of frames, or the guard would go quiet the day a step takes one
    /// frame more and the edit started landing before the layer was read — where
    /// there is nothing to repair and the assertion passes for the wrong reason.
    ///
    /// **The edit lands on the *upper* of two layers**, which is what makes this
    /// say anything about *which* layer was repaired. On a stack of one every
    /// index is zero, so a `disturb` that marked `stale[0]` whatever slot it was
    /// handed — or one whose slot lookup always answered `Some(0)` — would pass.
    ///
    /// Demonstrated by mutation: with `Capture::disturb` no longer called from
    /// `touch_slot` the layer comes back as the colour before the edit while the
    /// preview comes back as the colour after it; with `stale[index]` written as
    /// `stale[0]` the lower layer is re-read instead and the upper one comes back
    /// stale.
    #[test]
    fn an_edit_during_a_capture_is_never_written_as_two_instants() {
        let Some((gpu, _serial)) = crate::gputest::lock() else {
            eprintln!("no GPU adapter available; skipping");
            return;
        };
        let mut loops = FrameLoop::new(gpu, "two-instants");
        let [lower, upper] = fixture_slots(&loops);

        const UNDER: [u8; 4] = [30, 60, 190, 255];
        const BEFORE: [u8; 4] = [200, 40, 40, 255];
        const AFTER: [u8; 4] = [40, 160, 60, 255];
        paint_slice(gpu, &mut loops, lower, UNDER);
        paint_slice(gpu, &mut loops, upper, BEFORE);

        // Spend frames until both layers have been read and the preview has not.
        // Two layers means three steps, so a linear cursor of 2 is exactly the
        // gap an edit has to land in for the halves to disagree.
        // **The sleep is what makes the state reachable, not the bound.** A step
        // advances only once its band's `map_async` has settled, which needs the
        // device to have finished the copy — so a loop that spends frames as
        // fast as it can asks a question the readback has not had time to answer
        // and reads `step` at 0 every time. On this machine the maps settle
        // between frames anyway and the guard passed at 64 iterations with no
        // wait; on a CI runner's software adapter it never left step 0, and all
        // four of these guards failed on their own vacuity assertions —
        // correctly, since they had exercised nothing. `run_until_written`
        // already sleeps for this reason and these were written without it.
        let mut between = false;
        for _ in 0..512 {
            loops.frame(gpu, true);
            std::thread::sleep(Duration::from_millis(1));
            if loops
                .canvases
                .get(&loops.id)
                .and_then(CanvasRenderer::capture_progress_for_test)
                .map(|(step, _)| step)
                == Some(2)
            {
                between = true;
                break;
            }
        }
        assert!(
            between,
            "the capture never sat between its layers and its preview, so this \
             guard exercised nothing",
        );

        paint_slice(gpu, &mut loops, upper, AFTER);
        loops.run_until_written(gpu);
        assert!(loops.theirs.exists(), "the document was never written");

        let (layers, merged) = colours_written(&loops.theirs);
        assert_eq!(
            layers,
            vec![UNDER, AFTER],
            "the archive's layers are not the document as it stood: the edited \
             one was written from before the edit, or the wrong one was read \
             again",
        );
        // The upper layer is opaque and covers the canvas, so the flattened
        // preview is exactly it. Both halves come off the same capture.
        assert_eq!(
            merged, AFTER,
            "the archive holds layers and a flattened preview from two different \
             instants of the document",
        );
    }

    /// An edit landing part-way through a *banded* step must not write the layer
    /// torn across two instants.
    ///
    /// The other guard's edit lands between two steps, which `index < step`
    /// catches on its own. This one lands while the step reading that very slice
    /// is half done — the case `Capture::started` exists for, and the only one
    /// where the damage is inside a single layer rather than between two of
    /// them: the bands copied before the edit hold the old colour and the bands
    /// after it hold the new, in one PNG.
    ///
    /// A canvas large enough to band for real is one no CI runner should be
    /// asked for, so `set_readback_limit` does it the way every other banded
    /// test here does — one row a band on an 8-square document.
    ///
    /// Demonstrated by mutation: with `disturb`'s test narrowed to
    /// `index < self.step` the layer comes back holding both colours, and the
    /// other two guards stay green.
    #[test]
    fn an_edit_part_way_through_a_banded_step_does_not_tear_the_layer() {
        let Some((gpu, _serial)) = crate::gputest::lock() else {
            eprintln!("no GPU adapter available; skipping");
            return;
        };
        let mut loops = FrameLoop::new(gpu, "torn");
        // The **lower** layer, because that is the one step 0 reads and the row
        // cursor below is read against step 0.
        let [slot, upper] = fixture_slots(&loops);

        const BEFORE: [u8; 4] = [200, 40, 40, 255];
        const AFTER: [u8; 4] = [40, 160, 60, 255];
        paint_slice(gpu, &mut loops, slot, BEFORE);
        // Opaque, so it has pixels to be written and trimmed to; nothing here
        // reads it.
        paint_slice(gpu, &mut loops, upper, [90, 90, 90, 255]);
        // One padded row, so every step of this capture is eight bands.
        loops
            .canvases
            .get_mut(&loops.id)
            .expect("a renderer")
            .set_readback_limit(u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT));

        // Part-way through the layer's own step: some of its rows are out of the
        // staging buffer and the rest have not been copied yet.
        // Sleeping for the reason the two-instants guard above gives: a band
        // that has not settled leaves `row` at 0 however many frames are spent.
        let mut inside = false;
        for _ in 0..512 {
            loops.frame(gpu, true);
            std::thread::sleep(Duration::from_millis(1));
            if matches!(
                loops
                    .canvases
                    .get(&loops.id)
                    .and_then(CanvasRenderer::capture_progress_for_test),
                Some((0, row)) if row > 0
            ) {
                inside = true;
                break;
            }
        }
        assert!(
            inside,
            "the capture never sat part-way through its layer, so this guard \
             exercised nothing",
        );

        paint_slice(gpu, &mut loops, slot, AFTER);
        loops.run_until_written(gpu);
        assert!(loops.theirs.exists(), "the document was never written");

        let bytes = layer_written(&loops.theirs, 0);
        assert!(
            bytes.as_chunks::<4>().0.iter().all(|p| *p == AFTER),
            "the layer was written from the bands read before the edit and the \
             bands read after it: {:?}",
            bytes
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| [p[0], p[1], p[2], p[3]])
                .collect::<std::collections::BTreeSet<_>>(),
        );
    }

    /// A capture disturbed over and over must still end in a written file once
    /// the painting stops.
    ///
    /// Re-reading what an edit made stale is a fixed point, and somebody
    /// painting without pause on a layer the capture has already walked past can
    /// hold it away from that point for ever. Only one capture runs at a time,
    /// so an unbounded one would starve **every other open document's** autosave
    /// as well as its own — which is worse than the mixed file the re-read
    /// exists to prevent, and just as silent. `Capture::rereads` bounds it: the
    /// capture gives up, the scheduler waits rather than starting another into
    /// the same painting, and the next attempt writes the document.
    ///
    /// The interval is zero here, so the `defer` on giving up costs nothing and
    /// the run continues immediately — which is deliberate. What this measures
    /// is that giving up is **recoverable**, not how long the wait is; asserting
    /// a duration would be asserting wall-clock time, which nothing here may do.
    ///
    /// Demonstrated by mutation: with `rereads` never decremented the capture
    /// never gives up, `captures_given_up` stays at zero and the first assertion
    /// fails.
    #[test]
    fn a_capture_disturbed_over_and_over_still_writes_the_document_in_the_end() {
        let Some((gpu, _serial)) = crate::gputest::lock() else {
            eprintln!("no GPU adapter available; skipping");
            return;
        };
        let mut loops = FrameLoop::new(gpu, "storm");
        let [lower, upper] = fixture_slots(&loops);

        const UNDER: [u8; 4] = [30, 60, 190, 255];
        const AFTER: [u8; 4] = [40, 160, 60, 255];
        paint_slice(gpu, &mut loops, lower, UNDER);
        paint_slice(gpu, &mut loops, upper, [200, 40, 40, 255]);

        // Somebody painting without ever pausing. Every frame, so nothing the
        // capture reads is ever still what the document holds by the time the
        // next step is recorded.
        for _ in 0..400 {
            loops.frame(gpu, true);
            // As above: without this the capture never advances a step, so the
            // storm has nothing to disturb and the re-read budget is never spent.
            std::thread::sleep(Duration::from_millis(1));
            paint_slice(gpu, &mut loops, upper, AFTER);
        }
        assert!(
            !loops.theirs.exists(),
            "the document was written while it was being edited every frame, so \
             the rest of this guard would say nothing",
        );
        assert!(
            loops
                .canvases
                .get(&loops.id)
                .map(CanvasRenderer::captures_given_up)
                .unwrap_or(0)
                > 0,
            "no capture ever gave up, so the budget that bounds the re-read was \
             never reached and this guard exercised nothing",
        );

        // The painting stops. Nothing further disturbs the capture, so the fixed
        // point settles and the file lands.
        loops.run_until_written(gpu);
        assert!(
            loops.theirs.exists() && loops.ours.exists(),
            "a document disturbed until its capture gave up was never autosaved \
             again",
        );
        let (layers, merged) = colours_written(&loops.theirs);
        assert_eq!(layers, vec![UNDER, AFTER], "two instants in one archive");
        assert_eq!(merged, AFTER);
    }

    /// A capture that gave up must wait for the ordinary interval rather than
    /// starting another into the same painting on the next frame.
    ///
    /// This is the half of the remedy that lives in `collect`, and the
    /// disturbed-over-and-over guard above cannot see it: that one runs at an
    /// interval of zero, where deferring is a no-op by construction. Without the
    /// `defer` a document being painted continuously begins a capture, spends
    /// its whole re-read budget on the same painting, gives up, and begins
    /// another on the very next frame — for as long as somebody is working, with
    /// one staging buffer held throughout and every *other* open document's
    /// autosave waiting behind it, since only one capture runs at a time.
    ///
    /// The interval is real here and the document is made overdue by hand, so
    /// what is measured is the scheduler declining to start rather than a
    /// duration: no wall-clock figure is asserted.
    ///
    /// Demonstrated by mutation: with the `defer` taken out of `collect` a
    /// capture starts again at once, runs to completion now that the painting
    /// has stopped, and the file appears.
    #[test]
    fn a_capture_that_gave_up_waits_rather_than_starting_another_at_once() {
        let Some((gpu, _serial)) = crate::gputest::lock() else {
            eprintln!("no GPU adapter available; skipping");
            return;
        };
        let mut loops = FrameLoop::new(gpu, "waits");
        let [lower, upper] = fixture_slots(&loops);
        paint_slice(gpu, &mut loops, lower, [30, 60, 190, 255]);
        paint_slice(gpu, &mut loops, upper, [200, 40, 40, 255]);

        // An ordinary cadence, with the document already past due — which is the
        // state every autosave starts from.
        let interval = Duration::from_secs(600);
        loops.editor.autosave.interval = interval;
        loops
            .editor
            .autosave
            .docs
            .get_mut(&loops.id)
            .expect("a record")
            .last = Instant::now() - interval;

        let mut gave_up = false;
        for _ in 0..600 {
            loops.frame(gpu, true);
            // As above: no capture can give up until one has advanced far
            // enough to spend its budget, and none advances without the wait.
            std::thread::sleep(Duration::from_millis(1));
            paint_slice(gpu, &mut loops, upper, [40, 160, 60, 255]);
            if loops
                .canvases
                .get(&loops.id)
                .map(CanvasRenderer::captures_given_up)
                .unwrap_or(0)
                > 0
            {
                gave_up = true;
                break;
            }
        }
        assert!(
            gave_up,
            "no capture ever gave up, so this guard exercised nothing",
        );
        assert!(
            !loops.theirs.exists(),
            "a capture completed while the document was edited every frame",
        );

        // The painting stops, and there is plenty of time for a capture begun
        // now to finish. Nothing should begin one.
        for _ in 0..200 {
            loops.frame(gpu, true);
        }
        assert!(
            !loops.editor.autosave.capturing() && !loops.theirs.exists(),
            "a capture that gave up was started again on the spot rather than \
             waiting for the ordinary interval",
        );

        // **And it is a wait rather than a stop**, which the assertion above
        // cannot tell apart: anything that gave up on autosaving this document
        // altogether would pass it. Winding the clock on is what an interval
        // elapsing does, and the document is written on the next quiet frames.
        loops
            .editor
            .autosave
            .docs
            .get_mut(&loops.id)
            .expect("a record")
            .last = Instant::now() - interval;
        loops.run_until_written(gpu);
        assert!(
            loops.theirs.exists() && loops.ours.exists(),
            "the document was never autosaved again after one capture gave up",
        );
    }

    #[test]
    fn a_title_that_is_not_a_file_name_still_becomes_one() {
        assert_eq!(stem_of("hands"), "hands");
        assert_eq!(stem_of("study: hands/feet"), "study- hands-feet");
        assert_eq!(stem_of(""), "untitled");
        assert_eq!(stem_of("///"), "untitled");
        assert_eq!(stem_of(&"x".repeat(200)).len(), 48);
        // Names Windows refuses outright, and leading or trailing spaces.
        assert!(!stem_of("a<b>c:d\"e|f?g*h").contains(['<', '>', ':', '"', '|', '?', '*']));
        assert_eq!(stem_of("  spaced  "), "spaced");
    }

    #[test]
    fn the_name_digest_is_the_same_one_next_week() {
        // Pinned rather than merely deterministic: `DefaultHasher` is
        // deterministic within a build too, and changes between Rust releases,
        // which would rename every internal copy on an upgrade.
        assert_eq!(digest(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(digest(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(
            internal_name("hands", 0x0123_4567_89ab_cdef),
            "hands-0123456789abcdef.ora"
        );
    }

    // --- folders ------------------------------------------------------------

    /// A snapshot of a stack with a folder in it, bottom first:
    ///
    /// ```text
    ///   3  Above          slot 2
    ///   2  Group          folder, no slot
    ///   1    Inside       slot 1, with a mask
    ///   0  Below          slot 0
    /// ```
    fn nested_candidate() -> Candidate {
        let layer = |name: &str, slot: u32, depth: u8, mask: Option<u32>| LayerMeta {
            name: name.to_string(),
            visible: true,
            opacity: 1.0,
            blend: BlendMode::Normal,
            slot: Some(slot),
            depth,
            folder: false,
            mask,
            effects: Vec::new(),
            text: None,
            vector: None,
            clipped: false,
            locked: false,
            link: None,
        };
        let mut doc = candidate(Session::default().active_id(), "nested");
        doc.layers = vec![
            layer("Below", 0, 0, None),
            layer("Inside", 1, 1, Some(3)),
            LayerMeta {
                name: "Group".to_string(),
                visible: true,
                opacity: 1.0,
                blend: BlendMode::Normal,
                slot: None,
                depth: 0,
                folder: true,
                mask: None,
                effects: Vec::new(),
                text: None,
                vector: None,
                clipped: false,
                locked: false,
                link: None,
            },
            layer("Above", 2, 0, None),
        ];
        doc
    }

    /// **A folder is read back as nothing, so the capture is shorter than the
    /// stack**, and every layer above a folder would be handed the pixels of
    /// the one below it by a positional zip. That is somebody's unattended file
    /// written with its layers shifted, which is why `pixel_index` exists.
    #[test]
    fn a_folder_does_not_shift_a_layer_onto_another_layers_pixels() {
        let doc = nested_candidate();
        assert_eq!(
            doc.slots(),
            vec![0, 1, 2, 3],
            "three layer slices then the one mask, and no folder"
        );

        // Entry position -> where its pixels are in the capture. The folder at
        // 2 has none, and "Above" at 3 must not be handed slot 1's.
        assert_eq!(doc.pixel_index(0), Some(0), "Below");
        assert_eq!(doc.pixel_index(1), Some(1), "Inside");
        assert_eq!(doc.pixel_index(2), None, "the folder holds no pixels");
        assert_eq!(doc.pixel_index(3), Some(2), "Above, not shifted down one");
        assert_eq!(doc.pixel_index(9), None, "off the end");

        // Every layer's index into the capture names its own slice.
        for (entry, meta) in doc.layers.iter().enumerate() {
            let Some(slot) = meta.slot else { continue };
            let k = doc.pixel_index(entry).expect("a layer has pixels");
            assert_eq!(
                doc.slots()[k],
                slot,
                "layer “{}” was pointed at another layer's pixels",
                meta.name
            );
        }
    }

    /// The mask tail begins past every *layer* slice, which is the count of
    /// entries that have one — not the entry count, which folders inflate. Get
    /// that wrong and a masked layer is written with a layer's pixels as its
    /// mask, hiding whatever it covers.
    #[test]
    fn a_folder_does_not_shift_the_mask_tail() {
        let doc = nested_candidate();
        let k = doc.mask_index(1).expect("“Inside” has a mask");
        assert_eq!(doc.slots()[k], 3, "that is the mask's own slice");
        assert_eq!(doc.mask_index(0), None);
        assert_eq!(doc.mask_index(2), None, "a folder has no mask");
        assert_eq!(doc.mask_index(3), None);
    }

    /// The flattened preview the file carries has to match the screen, so the
    /// snapshot's reading of "is this drawn" has to match
    /// `LayerStack::effective_visible`'s. A folder contributes no draw and its
    /// eye reaches its contents.
    #[test]
    fn the_preview_hides_what_a_hidden_folder_hides() {
        let mut doc = nested_candidate();
        assert_eq!(doc.draws().len(), 3, "the folder is not a draw");
        assert!(doc.draws().iter().all(|d| d.visible));

        doc.layers[2].visible = false;
        let draws = doc.draws();
        assert_eq!(
            draws.iter().map(|d| d.visible).collect::<Vec<_>>(),
            vec![true, false, true],
            "only the layer inside the folder goes"
        );

        // And against the model, which is the rule this is a second reading
        // of. The same shape, built through the public API: three layers with
        // the middle one grouped.
        let mut stack = umber_core::LayerStack::new();
        stack.add();
        stack.add();
        stack.set_active(1);
        stack
            .group(&[1])
            .expect("the middle layer alone in a group");
        assert_eq!(
            stack
                .layers()
                .iter()
                .map(|l| (l.depth, l.is_folder()))
                .collect::<Vec<_>>(),
            doc.layers
                .iter()
                .map(|l| (l.depth, l.folder))
                .collect::<Vec<_>>(),
            "the fixture and the model are not the same shape"
        );
        for (i, meta) in doc.layers.iter().enumerate() {
            stack.get_mut(i).unwrap().visible = meta.visible;
        }
        for i in 0..doc.layers.len() {
            assert_eq!(
                doc.effective_visible(i),
                stack.effective_visible(i),
                "the snapshot and the model disagree about entry {i}"
            );
        }
    }

    // --- offering a copy back -----------------------------------------------

    /// The moment every `seconds_ago` in these tests is measured against.
    fn noon() -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
    }

    fn marked(
        title: &str,
        path: Option<&str>,
        copy: Option<&str>,
        modified: bool,
    ) -> MarkedDocument {
        MarkedDocument {
            title: title.to_string(),
            path: path.map(str::to_string),
            copy: copy.map(str::to_string),
            modified,
        }
    }

    fn record_of(documents: Vec<MarkedDocument>) -> SessionRecord {
        SessionRecord {
            format: MARK_FORMAT,
            version: "0.0.5".to_string(),
            documents,
        }
    }

    /// The directory a made-up file system keeps its internal copies in.
    /// Every `copy` in these fixtures is a name an autosave writes, inside it —
    /// which is what [`ours`] demands and `a_copy_outside_the_autosave_folder_
    /// is_not_one_of_ours` is about.
    const COPIES: &str = "/data/autosave";

    /// A reading of a made-up file system: a path, and when it was last
    /// written. Anything not in the list does not exist.
    fn readings(entries: &[(&str, SystemTime)]) -> impl Fn(&Path) -> Option<SystemTime> + use<> {
        let owned: Vec<(PathBuf, SystemTime)> = entries
            .iter()
            .map(|(p, t)| (PathBuf::from(p), *t))
            .collect();
        move |path: &Path| owned.iter().find(|(p, _)| p == path).map(|(_, t)| *t)
    }

    /// The document with nowhere else to go. A never-saved painting's copy is
    /// the only record of it that exists, so it is always worth offering.
    #[test]
    fn a_never_saved_documents_copy_is_always_offered() {
        let record = record_of(vec![marked(
            "Untitled 3",
            None,
            Some("/data/autosave/u-1111111111111111.ora"),
            true,
        )]);
        let read = readings(&[(
            "/data/autosave/u-1111111111111111.ora",
            noon() - Duration::from_secs(240),
        )]);
        let (found, at_risk) = offer_from(&record, noon(), Path::new(COPIES), &read);

        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].title, "Untitled 3");
        assert_eq!(found[0].original, None, "there is no file to save back to");
        assert_eq!(found[0].seconds_ago, 240);
        assert!(at_risk.is_empty());
    }

    /// The case the whole comparison exists for: the painter's own file is at
    /// least as new as the copy, so the copy holds nothing they do not already
    /// have. Offering it would be asking somebody to choose between two
    /// identical documents.
    #[test]
    fn a_copy_the_painters_own_file_already_holds_is_not_offered() {
        let record = record_of(vec![marked(
            "hands.ora",
            Some("/work/hands.ora"),
            Some("/data/autosave/hands-2222222222222222.ora"),
            false,
        )]);
        // The internal copy is written first and the painter's file a moment
        // later, which is the ordinary case and must not read as "behind".
        let copy_at = noon() - Duration::from_secs(300);
        let read = readings(&[
            ("/data/autosave/hands-2222222222222222.ora", copy_at),
            ("/work/hands.ora", copy_at + Duration::from_millis(400)),
        ]);
        let (found, at_risk) = offer_from(&record, noon(), Path::new(COPIES), &read);
        assert!(found.is_empty(), "{found:?}");
        assert!(at_risk.is_empty());
    }

    /// A picture opened out of another format is not the document's own file,
    /// so it neither stands in for the copy nor is written back to.
    #[test]
    fn a_file_of_another_format_is_never_the_one_a_recovery_saves_to() {
        let copy = "/data/autosave/hands-2222222222222222.ora";
        let record = record_of(vec![marked(
            "hands.psd",
            Some("/work/hands.psd"),
            Some(copy),
            true,
        )]);
        let read = readings(&[(copy, noon()), ("/work/hands.psd", noon())]);
        let (found, _) = offer_from(&record, noon(), Path::new(COPIES), &read);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(found[0].original, None);
    }

    /// And its opposite: a copy written after the last Save is the only thing
    /// that holds what came in between.
    #[test]
    fn a_copy_newer_than_the_painters_own_file_is_offered_against_it() {
        let record = record_of(vec![marked(
            "hands.ora",
            Some("/work/hands.ora"),
            Some("/data/autosave/hands-2222222222222222.ora"),
            true,
        )]);
        let read = readings(&[
            (
                "/data/autosave/hands-2222222222222222.ora",
                noon() - Duration::from_secs(60),
            ),
            ("/work/hands.ora", noon() - Duration::from_secs(3600)),
        ]);
        let (found, _) = offer_from(&record, noon(), Path::new(COPIES), &read);
        assert_eq!(found.len(), 1, "{found:?}");
        assert_eq!(
            found[0].original.as_deref(),
            Some(Path::new("/work/hands.ora")),
            "a recovered document has to point at the painter's own file, or a \
             Save writes into the autosave folder",
        );
    }

    /// A document that held work and has no copy is **named**, not passed over.
    /// A dialog that offers two documents back and is silent about the third
    /// reads as a promise about the third — the rule `Report::at_risk` keeps.
    #[test]
    fn a_document_with_no_copy_is_named_rather_than_passed_over() {
        let record = record_of(vec![
            marked("Untitled 4", None, None, true),
            // The copy was chosen but the write never landed, which looks
            // exactly the same from here and must be read the same way.
            marked(
                "Untitled 5",
                None,
                Some("/data/autosave/gone-3333333333333333.ora"),
                true,
            ),
            // Nothing to lose, so nothing to say about it at all.
            marked("reference.ora", Some("/work/reference.ora"), None, false),
        ]);
        let read = readings(&[]);
        let (found, at_risk) = offer_from(&record, noon(), Path::new(COPIES), &read);
        assert!(found.is_empty(), "{found:?}");
        assert_eq!(at_risk, ["Untitled 4", "Untitled 5"]);
    }

    /// The marker is the one path in this module Umber did not build itself,
    /// and `Reaper` already says why "the callers only pass internal paths" is
    /// not good enough. A `copy` naming somewhere else is refused — which is
    /// also what stops a marker naming the painter's *own* document from having
    /// it opened, marked modified and offered back as a copy of itself.
    #[test]
    fn a_copy_outside_the_autosave_folder_is_not_one_of_ours() {
        let now = noon();
        let recent = now - Duration::from_secs(60);
        for (case, copy) in [
            ("the painter's own document", "/work/hands.ora"),
            ("a subdirectory of the copies", "/data/autosave/deep/x.ora"),
            ("a name no autosave writes", "/data/autosave/notes.txt"),
            ("a walk back out", "/data/autosave/../../etc/passwd"),
        ] {
            let record = record_of(vec![marked("hands.ora", None, Some(copy), true)]);
            let read = readings(&[(copy, recent)]);
            let (found, at_risk) = offer_from(&record, now, Path::new(COPIES), &read);
            assert!(found.is_empty(), "{case} was offered: {found:?}");
            // Not silently dropped either: the document held work and Umber has
            // nothing it can hand back, which is what `at_risk` is for.
            assert_eq!(at_risk, ["hands.ora"], "{case}");
        }
    }

    /// A clock put back, or a copy restored from a backup. "In the future" is
    /// not a duration, and printing a wrapped one would be worse than the
    /// coarsest possible truth.
    #[test]
    fn a_copy_dated_in_the_future_reads_as_moments_ago() {
        let record = record_of(vec![marked(
            "a",
            None,
            Some("/data/autosave/a-4444444444444444.ora"),
            true,
        )]);
        let read = readings(&[(
            "/data/autosave/a-4444444444444444.ora",
            noon() + Duration::from_secs(3600),
        )]);
        let (found, _) = offer_from(&record, noon(), Path::new(COPIES), &read);
        assert_eq!(found[0].seconds_ago, 0);
        assert!(
            found[0].note().contains("moments ago"),
            "{}",
            found[0].note()
        );
    }

    // --- the marker ---------------------------------------------------------

    /// The rule the whole feature rests on, and the reason [`Marks`] is a
    /// second, much smaller deleter rather than a widened [`Reaper`]: nothing
    /// on the recovery path may reach a document. Recovering a copy is a read,
    /// and declining one leaves it where it is.
    #[test]
    fn a_marks_deleter_refuses_a_document() {
        let root = scratch("marks-root");
        let elsewhere = scratch("marks-elsewhere");

        // An autosave copy sitting in the sessions directory — which cannot
        // happen, and is exactly the thing that must be refused if it does.
        let copy = root.join("hands-0123456789abcdef.ora");
        std::fs::write(&copy, b"an afternoon").expect("write");
        // A foreign `.json`, which is not ours to delete either.
        let foreign = root.join("settings.json");
        std::fs::write(&foreign, b"{}").expect("write");
        // A real marker, outside the root.
        let outside = elsewhere.join("00000000deadbeef.json");
        std::fs::write(&outside, b"{}").expect("write");

        let marks = Marks::new(&root).expect("marks");
        assert_eq!(marks.remove(&copy), Err(Refused::NotASessionMark));
        assert!(
            copy.exists(),
            "a document was deleted by the marker deleter"
        );
        assert_eq!(marks.remove(&foreign), Err(Refused::NotASessionMark));
        assert!(foreign.exists());
        assert_eq!(marks.remove(&outside), Err(Refused::Outside));
        assert!(outside.exists());

        // It does not descend, and a directory is not a candidate.
        let nested = root.join("nested");
        std::fs::create_dir_all(&nested).expect("nested");
        let inner = nested.join("00000000deadbeef.json");
        std::fs::write(&inner, b"{}").expect("write");
        assert_eq!(marks.remove(&inner), Err(Refused::Outside));
        assert!(inner.exists());

        let dressed = root.join("00000000cafebabe.json");
        std::fs::create_dir_all(&dressed).expect("directory");
        assert_eq!(marks.remove(&dressed), Err(Refused::NotAPlainFile));
        assert!(dressed.exists());

        // And the listing only ever sees markers, so nothing else can be
        // handed to `remove` in the first place.
        assert!(
            marks.list().iter().all(|p| is_mark_name(p)),
            "{:?}",
            marks.list()
        );

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&elsewhere);
    }

    #[test]
    fn only_a_name_this_module_writes_is_a_marker() {
        assert!(is_mark_name(Path::new("0123456789abcdef.json")));
        assert!(is_mark_name(Path::new("/a/b/00000000DEADBEEF.json")));
        assert!(
            !is_mark_name(Path::new("0123456789abcde.json")),
            "15 digits"
        );
        assert!(
            !is_mark_name(Path::new("0123456789abcdefg.json")),
            "not hex"
        );
        assert!(!is_mark_name(Path::new("session.json")));
        assert!(!is_mark_name(Path::new("0123456789abcdef.ora")));
    }

    /// A running Umber's marker is locked, and a second copy of Umber must read
    /// that as "still running" rather than offering its documents back. Two
    /// windows open on one machine is an ordinary thing to do, and recovering
    /// the other one's painting into this one would put two processes on one
    /// file.
    #[test]
    fn a_marker_a_running_umber_holds_is_left_alone() {
        let dir = scratch("marker-live");
        let mut mark = SessionMark::open(&dir, 0x00c0_ffee_0000_0001).expect("marker");
        mark.write(&record_of(vec![marked("hands.ora", None, None, true)]))
            .expect("write");
        assert!(
            claim_if_abandoned(mark.path()).is_none(),
            "a live session's marker was read as abandoned",
        );

        // A second claim on the same name is refused, and — the part that is
        // easy to get wrong — refused *without* having emptied the first one on
        // the way. `open` deliberately does not truncate, because the file has
        // to be opened before it can be locked.
        assert!(
            SessionMark::open(&dir, 0x00c0_ffee_0000_0001).is_err(),
            "two sessions took the same marker",
        );
        assert_eq!(
            std::fs::metadata(mark.path()).map(|m| m.len() > 0).ok(),
            Some(true),
            "a refused claim emptied the record of the session that holds it",
        );

        // The same file once its holder has gone, however it went — the lock is
        // the operating system's and it is released with the handle.
        let path = mark.path().to_path_buf();
        drop(mark);
        assert!(
            claim_if_abandoned(&path).is_some(),
            "a marker whose session has gone was read as live",
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The whole signal, end to end. A run that ends on purpose takes its
    /// marker down; one that stops leaves it, and what it left is what the next
    /// start offers.
    #[test]
    fn a_session_that_stopped_offers_its_copies_and_one_that_ended_does_not() {
        // The sessions directory is nested *inside* the one the copies are in,
        // as it is in a real installation — which is also what makes a copy in
        // it one of ours. See `ours`.
        let copies = scratch("marker-copies");
        let dir = copies.join(SESSIONS_DIR);
        let copy = copies.join("hands-0123456789abcdef.ora");
        touch(&copy, Duration::from_secs(120));

        // A session that stopped: a marker with a document in it, and nobody
        // holding it.
        let mut stopped = SessionMark::open(&dir, 0x0000_0000_0000_0011).expect("marker");
        stopped
            .write(&record_of(vec![marked(
                "hands.ora",
                None,
                Some(&copy.display().to_string()),
                true,
            )]))
            .expect("write");
        let stopped_path = stopped.path().to_path_buf();
        drop(stopped);

        let (offer, held) = collect_offer(&dir, SystemTime::now());
        assert_eq!(offer.found.len(), 1, "{offer:?}");
        assert_eq!(offer.found[0].title, "hands.ora");
        // Compared by name: `Marks` canonicalises, which on Windows puts a
        // verbatim prefix in front of everything it hands back.
        assert_eq!(
            offer
                .marks
                .iter()
                .map(|p| p.file_name())
                .collect::<Vec<_>>(),
            vec![stopped_path.file_name()],
        );
        assert!(
            stopped_path.exists(),
            "a marker that had something to offer was thrown away before the \
             offer could be answered",
        );
        assert!(copy.exists(), "reading an offer must not touch the copies");

        // And it is **held** while the offer stands, so a second Umber started
        // in the minutes somebody spends reading the dialog cannot read the
        // same marker as abandoned and offer the same painting again.
        assert_eq!(held.len(), 1);
        assert!(
            claim_if_abandoned(&stopped_path).is_none(),
            "the marker behind a live offer was there for the taking",
        );

        // Answered: the marker goes and the copy stays. That is the whole of
        // why "not now" is a safe answer.
        let mut autosave = Autosave {
            marks_dir: Some(dir.clone()),
            claimed: held,
            ..Autosave::default()
        };
        autosave.forget_marks(&offer.marks);
        assert!(!stopped_path.exists());
        assert!(copy.exists(), "declining an offer deleted a document");
        assert!(collect_offer(&dir, SystemTime::now()).0.is_empty());

        let _ = std::fs::remove_dir_all(&copies);
    }

    /// A marker whose copies have all expired, or that never got as far as
    /// writing one, names nothing. Forgotten on the spot rather than left for a
    /// dialog that would have no rows in it — otherwise the directory fills
    /// with markers nothing will ever answer for.
    #[test]
    fn a_marker_with_nothing_to_offer_is_forgotten_rather_than_kept() {
        let dir = scratch("marker-empty");
        let mut empty = SessionMark::open(&dir, 0x0000_0000_0000_0022).expect("marker");
        empty
            .write(&record_of(vec![marked(
                "saved.ora",
                Some("/work/x.ora"),
                None,
                false,
            )]))
            .expect("write");
        let path = empty.path().to_path_buf();
        drop(empty);

        let (offer, held) = collect_offer(&dir, SystemTime::now());
        assert!(offer.is_empty(), "{offer:?}");
        assert!(
            held.is_empty(),
            "a marker that offered nothing was held on to"
        );
        assert!(!path.exists(), "a marker naming nothing was kept");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A marker that cannot be read is **kept**, where one that names nothing
    /// is forgotten. The two look alike from here and are not: a marker whose
    /// rewrite a power cut caught half done may still name copies that are
    /// sitting in the folder, and deleting the only record of them to save a
    /// few hundred bytes is the wrong way round.
    #[test]
    fn a_marker_that_cannot_be_read_is_kept_rather_than_thrown_away() {
        let dir = scratch("marker-unreadable");
        std::fs::create_dir_all(&dir).expect("dir");
        let torn = dir.join("00000000000000aa.json");
        std::fs::write(&torn, br#"{"format":1,"docum"#).expect("write");
        // And one from a build that knows a revision this one does not.
        let newer = dir.join("00000000000000bb.json");
        std::fs::write(&newer, br#"{"format":99,"documents":[]}"#).expect("write");

        let (offer, held) = collect_offer(&dir, SystemTime::now());
        assert!(offer.is_empty(), "{offer:?}");
        assert!(held.is_empty());
        assert!(torn.exists(), "a half-written marker was thrown away");
        assert!(newer.exists(), "a newer build's marker was thrown away");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A session that lost work it had no copy of has **nothing to offer**, so
    /// no dialog is raised — and that is the case, not the exception. An
    /// operating system restart force-kills applications and Umber refuses to
    /// close while a document holds unsaved work, so an ordinary reboot leaves
    /// a marker every time. A modal saying "your work is gone" with nothing to
    /// click, after every reboot, is not honesty.
    #[test]
    fn nothing_is_offered_for_work_there_is_no_copy_of() {
        let offer = Offer {
            marks: vec![PathBuf::from(
                "/data/autosave/sessions/00000000deadbeef.json",
            )],
            found: Vec::new(),
            at_risk: vec!["Untitled 4".to_string()],
        };
        assert!(offer.is_empty());
        // Beside something that *can* be offered it is drawn, which is the rule
        // `Report::at_risk` keeps: a list of two must not read as a promise
        // about the third.
        let offer = Offer {
            found: vec![Recoverable {
                title: "hands.ora".into(),
                original: None,
                copy: PathBuf::from("/data/autosave/hands-0123456789abcdef.ora"),
                seconds_ago: 60,
            }],
            ..offer
        };
        assert!(!offer.is_empty());
        assert_eq!(offer.at_risk, ["Untitled 4"]);
    }

    /// `begin_run` scans before it writes, so a fresh start never offers its
    /// own marker back to itself — and `end_run` takes it down again.
    #[test]
    fn a_run_does_not_offer_itself_and_cleans_up_after_itself() {
        let dir = scratch("marker-self");
        let mut autosave = Autosave {
            marks_dir: Some(dir.clone()),
            ..Autosave::default()
        };
        assert!(autosave.begin_run(SystemTime::now()).is_empty());
        assert!(
            autosave.mark.is_some(),
            "the run did not mark itself as running",
        );
        assert_eq!(Marks::new(&dir).expect("marks").list().len(), 1);

        // Once per run: a second call must not mint a second marker.
        assert!(autosave.begin_run(SystemTime::now()).is_empty());
        assert_eq!(Marks::new(&dir).expect("marks").list().len(), 1);

        autosave.end_run();
        assert!(Marks::new(&dir).expect("marks").list().is_empty());
        // And again, which is what happens if the loop is left twice.
        autosave.end_run();

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The marker has to follow the session, or a document closed or saved
    /// after its copy was written would be offered back — work somebody
    /// deliberately let go of.
    #[test]
    fn the_marker_follows_the_documents_and_costs_nothing_while_they_stand_still() {
        let dir = scratch("marker-follow");
        let mut autosave = Autosave {
            marks_dir: Some(dir.clone()),
            ..Autosave::default()
        };
        autosave.begin_run(SystemTime::now());
        let mut session = session_of(2);

        autosave.note_documents(&session);
        let path = autosave
            .mark
            .as_ref()
            .expect("a marker")
            .path()
            .to_path_buf();
        let titles = |record: &SessionRecord| -> Vec<String> {
            record.documents.iter().map(|d| d.title.clone()).collect()
        };
        assert_eq!(
            titles(&autosave.record(&session)),
            ["Untitled 1", "Untitled 2"],
        );

        // Nothing has moved, so nothing is written.
        let noted = autosave.noted;
        autosave.note_documents(&session);
        assert_eq!(
            autosave.noted, noted,
            "the marker was rewritten for nothing"
        );

        // A document closed drops out of the record, so the next start does not
        // offer back a painting somebody put down on purpose.
        session.remove(0);
        autosave.note_documents(&session);
        assert_ne!(autosave.noted, noted);

        // And what is on disk is what the record said. Read only once the
        // marker's handle has gone, because the lock covers the file's bytes:
        // a running session's marker cannot be read by anything else, which is
        // the same fact `is_abandoned` rests on.
        drop(autosave.mark.take());
        assert_eq!(
            record_at(&path).as_ref().map(titles),
            Some(vec!["Untitled 2".to_string()]),
        );

        autosave.end_run();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The record has to survive the file, and a record from a build that knew
    /// fewer fields has to load rather than throwing away the one thing that
    /// says where somebody's work is.
    #[test]
    fn a_record_survives_being_written_and_read_back() {
        let dir = scratch("marker-round-trip");
        let record = record_of(vec![marked(
            "hands.ora",
            Some("/work/hands.ora"),
            Some("/data/autosave/hands-2222222222222222.ora"),
            true,
        )]);
        let mut mark = SessionMark::open(&dir, 0x0000_0000_0000_0033).expect("marker");
        mark.write(&record).expect("write");
        // Rewritten shorter: the file must not keep the tail of what it said
        // before, which is what `set_len` is for.
        mark.write(&record_of(Vec::new())).expect("write");
        mark.write(&record).expect("write");
        let path = mark.path().to_path_buf();
        drop(mark);

        assert_eq!(record_at(&path), Some(record));

        std::fs::write(&path, r#"{"format":1,"documents":[{"title":"a"}]}"#).expect("write");
        let older = record_at(&path).expect("an older record loads");
        assert_eq!(older.documents.len(), 1);
        assert!(older.documents[0].copy.is_none());
        assert!(older.version.is_empty());

        std::fs::write(&path, b"not json at all").expect("write");
        assert_eq!(record_at(&path), None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_temporary_a_dead_write_leaves_is_recognised_as_ours() {
        assert!(is_autosave_name(Path::new("hands-0.ora")));
        assert!(is_autosave_name(Path::new("hands-0.ORA")));
        assert!(is_autosave_name(Path::new("hands-0.ora.saving")));
        // The shape `docformat::write_with` actually writes, which is the one
        // this has to recognise: the process and a counter follow `.saving`,
        // so the old exact match would leave every abandoned temporary in the
        // directory for ever — and it is now the only thing that clears one,
        // because a unique name means the next save no longer overwrites it.
        // Built from the real writer rather than typed out, so the two cannot
        // drift: whatever `write_with` names a temporary, this is asked about.
        let dir = scratch("temporary-shape");
        let target = dir.join("hands-0.ora");
        let seen = std::sync::Mutex::new(Vec::new());
        umber_core::docformat::write_with(&target, |_| {
            seen.lock().unwrap().extend(
                std::fs::read_dir(&dir)
                    .unwrap()
                    .filter_map(Result::ok)
                    .map(|e| e.file_name().to_string_lossy().into_owned()),
            );
            Ok(())
        })
        .expect("write");
        let live = seen.into_inner().unwrap();
        assert_eq!(live.len(), 1, "expected one temporary, saw {live:?}");
        assert_ne!(
            live[0], "hands-0.ora.saving",
            "the name stopped being unique"
        );
        assert!(
            is_autosave_name(Path::new(&live[0])),
            "`{}` is a temporary the reaper would refuse to clear up",
            live[0]
        );
        let _ = std::fs::remove_dir_all(&dir);

        assert!(!is_autosave_name(Path::new("hands.png")));
        assert!(!is_autosave_name(Path::new("hands")));
        assert!(!is_autosave_name(Path::new("orafile")));
        // Widening the temporary's spelling must not widen what the reaper
        // will delete. Anything after `.ora.saving` that is not the writer's
        // own `-<pid>-<n>` is a file somebody else put in Umber's folder.
        assert!(!is_autosave_name(Path::new("hands-0.ora.saving.bak")));
        assert!(!is_autosave_name(Path::new("hands-0.ora.savings")));
        assert!(!is_autosave_name(Path::new("hands-0.ora.saving-notes.txt")));
    }
}
