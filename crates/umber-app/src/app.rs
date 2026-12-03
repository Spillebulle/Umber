//! Window lifecycle, input translation and the frame loop.

use crate::canvasdlg;
use crate::crash;
use crate::editor::{self, Editor, FlipRefusal, Floating, Interaction, StepGate, Tool};
use crate::gesture;
use crate::gpuclock::GpuClock;
use crate::keylayout;
use crate::loading;
use crate::logo;
use crate::loupe;
use crate::perf;
use crate::session::{DocId, DocumentState};
use crate::shortcuts::{self, Action};
use crate::splash::{self, Splash};
use crate::swapchain;
use crate::sysclip::{self, Paste};
use crate::syscursor;
use crate::syspick;
use crate::tabs::{self, Notice};
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
use crate::taskbar;
use crate::theme;
use crate::thumbs;
use crate::ui;
use crate::update;
use crate::vram;
use glam::{UVec2, Vec2};
use std::borrow::Cow;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use umber_core::docformat::{self, Canvas, SaveDocument, SaveLayer};
use umber_core::export;
use umber_core::history::PatchPiece;
use umber_core::{
    Clip, Color, Dab, Document, Edit, EditBody, EditKind, EditRefusal, InputPoint, Jump,
    PixelPatch, PixelRect, SelectionOp, Transform,
};
use umber_render::{
    CanvasRenderer, CompositeParams, DabStyle, EffectFrame, FloatParams, FloatSource, Gpu,
    LayerDraw, LayerEffects, ProbeParams, Screen, Vram,
};
use winit::application::ApplicationHandler;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoopProxy};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::{Window, WindowId};

/// What a frame owes the eyedropper.
///
/// Three answers rather than a `bool`, because reading a pixel and *keeping* it
/// are different things: the loupe has to be on screen before the button goes
/// down, and a hover that wrote the painting colour would repaint the swatch
/// every time the pointer crossed the window. [`UmberApp::pick_aimed`] decides
/// which, and it is the only thing that produces one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Aimed {
    /// No pick in hand: nothing is read and the loupe comes off the screen.
    No,
    /// The eyedropper tool in hand with no button down. Read, show, keep
    /// nothing.
    Hovering,
    /// `Interaction::Picking` — a button is held, so the colour is taken.
    Dragging,
}

/// What one press of the zoom-in shortcut multiplies the camera by.
///
/// Deliberately a bigger step than a wheel notch's 1.12: a notch is one of
/// several the finger rolls through in a gesture, where a keypress is the whole
/// intent. Multiplicative rather than a ladder of fixed percentages, so it
/// composes with the wheel and the pinch instead of snapping away from them.
const ZOOM_KEY_STEP: f32 = 1.25;

/// What one press of a rotate key turns the view by, in degrees. Krita's, and a
/// whole number of them makes every right angle.
const TURN_STEP: f32 = 15.0;

/// Screen points the canvas moves for one notch of the wheel.
///
/// Points rather than pixels, so a scroll covers the same amount of the screen
/// on a HiDPI display as on an ordinary one.
const WHEEL_PAN_POINTS: f32 = 48.0;

/// What one notch of Ctrl and the wheel multiplies the zoom by.
const WHEEL_ZOOM_STEP: f32 = 1.12;

/// Pixels a trackpad reports for one notch's worth of scrolling.
///
/// Only the zoom needs this: it works in notches, and a trackpad reports a
/// distance. Panning uses the distance as it stands.
const WHEEL_PIXELS_PER_NOTCH: f32 = 60.0;

/// Whether the interface, rather than the document, owns a press at `screen`
/// (physical window pixels).
///
/// **Takes a position rather than reading `Editor::cursor`**, and that is the
/// whole point of it being a function of one. `cursor` is written by
/// `CursorMoved`, which is a *mouse* event; a pen on Windows Ink arrives as
/// `WindowEvent::Touch` through `WM_POINTER` and never produces one. Asking
/// this about the stale cursor tested every pen press against wherever the
/// mouse happened to be last — `(0, 0)` on a fresh launch, which is the menu
/// bar — so the press was ruled the interface's and dropped, and a tablet drew
/// nothing at all.
///
/// A free function because the caller holds `Graphics` mutably for the whole of
/// `window_event`, and the two things this needs are separate fields.
///
/// Three parts. This used to ask egui, via `response.consumed` and
/// `egui_wants_pointer_input()`. Both are built on
/// `Context::is_pointer_over_egui`, which since egui 0.35 answers *true
/// everywhere*: `CentralPanel` now consumes the root `Ui`'s cursor, so the
/// unused rect it tests against is empty by the end of the pass. With it true,
/// `egui_wants_pointer_input()` is true on every fresh press — and the press
/// that begins a stroke was being swallowed. So decide it here:
///
/// * `egui_is_using_pointer` — a slider or a scrollbar has the drag. The one
///   part of egui's answer that does not depend on the broken test, and the one
///   part that is not about a position.
/// * a non-background layer at `screen` — a menu, a popup, or a floating panel,
///   all of which are `Area`s and all of which sit over the canvas rather than
///   beside it.
/// * `pointer_over_canvas` — the canvas region itself, minus whatever the
///   layout and the scrollbars have claimed, computed from the same rect the
///   composite pass is given.
fn ui_owns_pointer(editor: &Editor, ctx: &egui::Context, screen: Vec2) -> bool {
    ctx.egui_is_using_pointer()
        || editor::over_egui_area(editor, ctx, screen)
        || !editor.pointer_over_canvas(screen)
}

/// Everything tied to a live window and GPU surface.
///
/// Kept in an `Option` on [`UmberApp`] because Android destroys and recreates
/// the surface across suspend/resume while the editor state must survive.
struct Graphics {
    window: Arc<Window>,
    /// What is drawn to, and the one thing here Android takes away.
    ///
    /// `None` only between a suspend and the resume after it. Everything else
    /// in this struct outlives the window: the device was made *for* a surface
    /// and is not tied to one, so the layers, the undo patches' slices and a
    /// floating transform are all still there when the artist comes back.
    surface: Option<wgpu::Surface<'static>>,
    /// Which native window `surface` was made for. See [`Graphics::follow_window`].
    #[cfg(target_os = "android")]
    surface_window: Option<usize>,
    config: wgpu::SurfaceConfiguration,
    gpu: Gpu,
    /// One renderer per open document, keyed by [`DocId`].
    ///
    /// A document's pixels live in its renderer's texture array, so switching
    /// tabs is a different key in this map — no reallocation, no re-upload and
    /// nothing copied. Keyed by id rather than by tab position because
    /// positions shift when a tab is closed and a texture array must not
    /// change owner underneath a document.
    canvases: HashMap<DocId, CanvasRenderer>,
    egui_ctx: egui::Context,
    egui_state: egui_winit::State,
    egui_renderer: egui_wgpu::Renderer,
    /// A reconfigure a frame asked for and could not carry out itself.
    ///
    /// Only ever set by a frame that kept its surface texture — a `Suboptimal`
    /// acquisition — because configuring while one is alive is refused by
    /// wgpu, fatally. See [`crate::swapchain`]; it is applied by
    /// [`Graphics::reconfigure_surface`] before the next acquisition.
    reconfigure_pending: bool,
    /// Listening for the chip to finish frames, while anybody is looking at the
    /// figures. See [`crate::gpuclock`].
    gpu_clock: Option<GpuClock>,
    /// When a frame may be drawn. See [`crate::pace`].
    #[cfg(target_os = "android")]
    pacer: crate::pace::Pacer,
}

impl Graphics {
    /// Configure the surface from `config`, and clear any pending request.
    ///
    /// The one route to `Surface::configure` after start-up, so "no surface
    /// texture may be alive here" is a property of one call site rather than
    /// of three. It also means a resize does not leave a deferred reconfigure
    /// behind it to be paid for a second time on the next frame.
    fn reconfigure_surface(&mut self) {
        if let Some(surface) = &self.surface {
            surface.configure(&self.gpu.device, &self.config);
        }
        self.reconfigure_pending = false;
    }

    /// Make a surface for the window as it is now, where there is none.
    ///
    /// The format is not asked for again. Every pipeline was built for the one
    /// in `config`, and the same device and the same kind of window answer the
    /// same way.
    fn restore_surface(&mut self) {
        if self.surface.is_some() {
            return;
        }
        match self.gpu.instance.create_surface(self.window.clone()) {
            Ok(surface) => {
                let size = self.window.inner_size();
                self.config.width = size.width.max(1);
                self.config.height = size.height.max(1);
                self.surface = Some(surface);
                self.reconfigure_surface();
            }
            // Nothing to draw on yet. The next resume or frame asks again.
            Err(e) => log::warn!("no surface for the window: {e}"),
        }
    }

    /// Keep the surface to the window Android has given us, if any.
    ///
    /// Asked of the platform rather than kept up by events, because an event
    /// can be missed: a file picker reads the queue itself while it is up (see
    /// `crate::android`), so winit may never say the window went and came back.
    /// Drawing to a window that has gone is an error the device reports as
    /// fatal.
    #[cfg(target_os = "android")]
    fn follow_window(&mut self) {
        let now = crate::android::window_id();
        if now == self.surface_window && self.surface.is_some() == now.is_some() {
            return;
        }
        self.surface = None;
        self.surface_window = now;
        if now.is_some() {
            self.restore_surface();
        }
    }

    /// No desktop takes a window away from under an application.
    #[cfg(not(target_os = "android"))]
    fn follow_window(&mut self) {}

    /// Give a document its own layer storage, cleared and ready to paint on.
    ///
    /// Built from an existing renderer where there is one: pipelines and
    /// shaders are shared, so this is a few textures rather than three shader
    /// compilations on the frame the user opened a document.
    /// `slots` is the document's slot high-water mark, not its layer count —
    /// see [`umber_core::LayerStack::slot_capacity_needed`]. It is what the
    /// array is *built* at: a renderer whose speculative floor was all it had
    /// would hand the commit and undo paths a slice index the texture array does
    /// not have, and one grown into the count afterwards would pay a growth's
    /// old-plus-new peak once per slice on the way. The clear below is therefore
    /// the only one — nothing grows here, so nothing clears a slice twice.
    fn add_canvas(&mut self, id: DocId, doc: &Document, slots: u32) {
        let size = doc.size;
        // Built at the count rather than grown to it. A growth holds the old
        // array and the new one at once, so an import that arrived a slice at a
        // time paid that peak at every step — see
        // [`CanvasRenderer::for_document`].
        let mut canvas = match self.canvases.values().next() {
            Some(existing) => existing.for_document(&self.gpu.device, &self.gpu.queue, size, slots),
            None => CanvasRenderer::new(
                &self.gpu.device,
                &self.gpu.queue,
                size,
                self.config.format,
                slots,
            ),
        };
        canvas.set_background(doc.background);
        self.install_canvas(id, canvas);
    }

    /// [`Graphics::add_canvas`]'s allocation, asked for rather than assumed, and
    /// **without a document to hang it on**.
    ///
    /// The split is what lets a caller refuse before anything has happened. A
    /// `DocId` only exists once the document is open, so an `add_canvas` that
    /// could fail would fail with the tab already on the strip and the stack
    /// already in the editor — and there is no way back from that but unwinding
    /// an open, which is a second implementation of closing a document. Building
    /// the storage first and installing it afterwards means a refusal leaves the
    /// session exactly as it was, which is the rule every other gate here keeps.
    ///
    /// The background is the caller's to set, because this does not take a
    /// `Document`: [`Graphics::add_canvas`] is what pairs the two, and a
    /// renderer cloned from another document's does not inherit it.
    /// Reserve a document's tile atlas, or report what the device refused.
    ///
    /// **`pages`, not slots.** Since the atlas has an allocator, a slot costs a
    /// slice of the page table and no storage at all, so there is nothing to
    /// reserve per layer; what has to exist up front is enough *pages* to hold
    /// the tiles about to be uploaded. `install_import` computes that from the
    /// piece set the reader handed it — which is exactly the residency signal,
    /// and for a `.clip` is block presence.
    fn make_canvas(&self, size: UVec2, pages: u32) -> Result<CanvasRenderer, Vram> {
        match self.canvases.values().next() {
            Some(existing) => {
                existing.try_for_document(&self.gpu.device, &self.gpu.queue, size, pages)
            }
            None => CanvasRenderer::try_new(
                &self.gpu.device,
                &self.gpu.queue,
                size,
                self.config.format,
                pages,
            ),
        }
    }

    /// Clear a document's storage and file it under its id.
    ///
    /// Shared by [`Graphics::add_canvas`] and the fallible route, so the clear
    /// is stated once: fresh textures hold whatever the allocation contained.
    fn install_canvas(&mut self, id: DocId, mut canvas: CanvasRenderer) {
        let mut enc = self
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("init-document"),
            });
        canvas.clear_all_layers(&self.gpu.queue);
        canvas.clear_stroke(&self.gpu.device, &mut enc);
        self.gpu.queue.submit(Some(enc.finish()));

        self.canvases.insert(id, canvas);
    }
}

/// The only thing that ever arrives on the event loop's user channel.
///
/// A background job has something to say. Under [`ControlFlow::Wait`] the loop
/// sleeps until an event arrives, and a value appearing in a channel is not an
/// event — so the thread sends one of these and the loop wakes to collect it.
/// It carries nothing: the value itself is in the channel, and the wake-up only
/// has to make a frame happen.
#[derive(Clone, Copy, Debug)]
pub struct Wake;

pub struct UmberApp {
    gfx: Option<Graphics>,
    editor: Editor,
    modifiers: ModifiersState,
    /// Theme currently pushed into egui's style, so restyling only happens on
    /// an actual change.
    ///
    /// The **resolved palette**, not the theme and accent it came from. The
    /// accent had to be in the key because it re-hues the palette and egui's
    /// own tokens carry it — keyed on the theme alone, picking a new accent
    /// left the selection fill and the hyperlink colour on the old hue until
    /// something else happened to trigger a restyle. A theme somebody is
    /// *editing* is the same argument taken one step further: its name does not
    /// change while its colours do, so anything short of the palette itself
    /// would leave the settings dialog showing the old colours while the cards
    /// beside it showed the new ones. It is 27 `Color32`s and it is compared
    /// once a frame.
    applied_theme: Option<theme::Palette>,
    bindings: Vec<shortcuts::Binding>,
    /// When egui next wants to be redrawn, if it does — a fading hover, a
    /// blinking caret. `None` means "sleep until something happens".
    ///
    /// Kept here rather than acted on inside [`Self::render`] because setting
    /// the control flow needs the [`ActiveEventLoop`], which only the handler
    /// methods are given.
    repaint_at: Option<std::time::Instant>,
    /// See [`UmberApp::file_command_from_key`].
    queued_file_command: Option<FileCommand>,
    /// Whether a dialog was up on the last frame.
    was_obscured: bool,
    /// Where a press landed that was *outside* the floating transform's box, in
    /// physical window pixels — for as long as it might still turn out to have
    /// been a click rather than a rotation.
    ///
    /// `Transform::grab` answers `Handle::Rotate` everywhere outside the box, so
    /// the geometry can no longer say which of the two an outside press is; only
    /// what the pointer does next can. Cleared the moment it travels past
    /// [`PUT_DOWN_SLOP`], and until then no rotation is applied at all — a
    /// release that puts the picture down must not first have nudged it a
    /// degree.
    ///
    /// Here rather than on `Floating` because it is the *pointer's* state, in
    /// physical pixels, and the same distinction the editor draws between a
    /// gesture and a document. Nothing about it survives the release.
    put_down_at: Option<Vec2>,
    /// Umber's hold on the desktop's clipboard, for pictures.
    ///
    /// On the application rather than in `Editor` for the reason `gfx` is: it
    /// is a resource the process holds, not something a document has, and a tab
    /// switch has nothing to do with it. `Editor::clipboard` — the `Clip`
    /// itself — stays where it is, above the `--- documents ---` line, because
    /// copying out of one document and into another is most of what a clipboard
    /// is for.
    sysclip: sysclip::Board,
    /// Where the eyedropper last read a colour from, in physical window pixels.
    ///
    /// **A pick is once per frame, never once per pointer event, and that is
    /// measured rather than cautious.** `examples/measure-screenpick.rs` puts
    /// one `GetPixel` against the desktop at about 7 ms on this machine — with
    /// `GetDC`/`ReleaseDC` at 9 µs, so there is no handle to cache and nothing
    /// to make cheaper. 7 ms is one refresh of a 144 Hz display, which is what
    /// it is: the read waits for the compositor rather than computing
    /// anything. Pointer events arrive far faster than that, so sampling on
    /// each one would put the event loop minutes behind a drag. The canvas half
    /// blocks on the GPU for its own reasons and answers to the same rule.
    ///
    /// So [`Self::pointer_moved`] records the position and asks for a frame,
    /// and [`Self::render`] takes at most one sample per frame — skipping it
    /// where the pointer has not moved since the last one, which is what keeps
    /// a stationary press from paying a refresh per frame for ever.
    ///
    /// On the application rather than in `Editor` for the reason `put_down_at`
    /// is: it is the pointer's state in physical pixels, and nothing about it
    /// survives the release.
    ///
    /// The view is in it as well as the pointer, because a key that turns or
    /// zooms the canvas puts another colour under a pointer held still, and a
    /// loupe still showing the old one would promise what a click does not take.
    picked_at: Option<(Vec2, umber_core::Camera, Vec2)>,
    /// Whether a transform-tool press on a vector layer has already said so.
    ///
    /// See [`LiftNotice`]. On the application for the reason `picked_at` is:
    /// it is about what the pointer has been doing, not about a document, and
    /// its key names the document itself.
    lift_notice: LiftNotice,
    /// A way to wake the loop from a worker.
    ///
    /// The update check and the autosave were each handed one at construction
    /// and kept it inside their own waker; the document loader is started and
    /// stopped per open, so the application holds this one.
    proxy: EventLoopProxy<Wake>,
    /// A document named on the command line, waiting for a device to open on.
    ///
    /// What a file manager passes when somebody double-clicks a `.clip`. It
    /// cannot be opened where it is read, because [`Self::open_path`] needs the
    /// adapter — it asks `max_texture_dimension_2d` whether the canvas can
    /// exist at all — so it is held here and spent at the end of
    /// [`Self::resumed`], on the far side of the one place that answer arrives.
    ///
    /// Taken rather than cleared, so nothing that comes through there again can
    /// open a second copy of the artist's document.
    opening: Option<PathBuf>,
}

/// How far the pointer may travel from a press outside the transform box before
/// that press stops being "put it down" and becomes a rotation, in physical
/// window pixels.
///
/// Physical rather than points, and small: it is the hand's wobble on a click,
/// not a deliberate movement. Anything much larger and a short deliberate turn
/// would commit instead of turning.
const PUT_DOWN_SLOP: f32 = 4.0;

/// Submit the frame's commands, and only then destroy the textures egui has
/// finished with.
///
/// The two are one function because putting them the other way round is a
/// crash, and a crash that reads like somebody else's bug.
/// `egui_wgpu::Renderer::free_texture` calls `wgpu::Texture::destroy`, which
/// takes effect **immediately** rather than when the last reference to the
/// texture goes: from that moment every recorded command naming it is invalid.
///
/// And a texture may legitimately be freed in the same pass that draws it. egui
/// frees one when the last `TextureHandle` to it is dropped, and a cache
/// replacing an entry mid-pass does exactly that — after an earlier widget has
/// already queued a `Shape` carrying the id. So this frame's paint jobs can and
/// do reference what this frame's `textures_delta.free` names. Destroying first
/// meant `Queue::submit` failing validation with "Texture with
/// 'egui_texid_Managed(N)' label has been destroyed", which under wgpu's
/// default handler is a panic that takes the application down with it. Opening
/// the brush library was enough: the Brushes panel and the browser draw the
/// same preset at two different row heights, and the second evicted the first's
/// preview texture after it had been painted.
///
/// After the submit it is safe, and needs no deferring by a frame: wgpu keeps
/// the underlying resource alive for as long as the submission using it. This
/// is what `egui_wgpu`'s own painter does, for the same reason, stated in the
/// same place.
///
/// **`crash::window` calls this too**, which is why it is `pub(crate)` and free
/// rather than a method: the crash reporter is a second process drawing a
/// second egui pass, it had its own copy of the ordering, and its copy was the
/// wrong way round. Anything given to this function must stay reachable from a
/// process with no `Editor`, no document and no `CanvasRenderer` — a `Graphics`
/// parameter, or anything that reads editor state, breaks the window whose
/// whole job is to survive Umber having stopped.
pub(crate) fn submit_frame(
    gpu: &Gpu,
    renderer: &mut egui_wgpu::Renderer,
    encoder: wgpu::CommandEncoder,
    finished: &[egui::TextureId],
) {
    gpu.queue.submit(Some(encoder.finish()));
    release_finished_textures(renderer, finished);
}

/// Hand egui's finished textures back.
///
/// Only ever called with nothing recorded and unsubmitted. [`submit_frame`] is
/// the one caller that has a command buffer, and it submits first; the two
/// direct callers — `UmberApp::render` and `crash::window`, each on the path
/// where the surface gave them nothing to draw into — have not created an
/// encoder yet. Calling it anywhere a frame's commands are recorded and
/// unsubmitted is the crash [`submit_frame`] describes.
pub(crate) fn release_finished_textures(
    renderer: &mut egui_wgpu::Renderer,
    finished: &[egui::TextureId],
) {
    for id in finished {
        renderer.free_texture(id);
    }
}

/// Bake `stack`'s effects on document `id`'s canvas and hand back the draws the
/// composite takes. `UmberApp::baked_draws`' body, apart so a stack other than
/// the screen's (a trace's, with layers hidden) is baked by the same lines.
/// `None` where the document has no canvas.
fn bake_stack(
    gfx: &mut Graphics,
    id: DocId,
    base: u32,
    stack: &[LayerEffects<'_>],
    frame: EffectFrame,
) -> Option<Vec<LayerDraw>> {
    let canvas = gfx.canvases.get_mut(&id)?;
    let mut encoder = gfx
        .gpu
        .device
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("bake-effects"),
        });
    let baked = canvas.bake_effects(
        &gfx.gpu.device,
        &gfx.gpu.queue,
        &mut encoder,
        base,
        stack,
        frame,
    );
    gfx.gpu.queue.submit(Some(encoder.finish()));
    Some(baked.draws)
}

/// What to say when the slot pool has nothing left for a text placement's layer.
///
/// One sentence, once, because it is raised from two arms of the same match and
/// two copies of a notice is how the two come to read differently.
fn no_slice_left() -> Notice {
    Notice {
        title: "There is no room for another layer".to_string(),
        lines: vec![editor::NO_SLICE_LINE.to_string()],
    }
}

impl UmberApp {
    /// Build the application around an event loop it can wake.
    ///
    /// The proxy is handed straight to the update check, which is the only
    /// thing that ever answers from off the main thread. Everything else in
    /// Umber reaches the loop through a window event.
    pub fn new(proxy: EventLoopProxy<Wake>, opening: Option<PathBuf>) -> Self {
        // Kept as well as handed out: opening a document reads it on a worker,
        // and that worker needs a way to say it has got somewhere. See
        // `loading.rs`.
        let keep = proxy.clone();
        let mut editor = Editor::default();
        let updates_proxy = proxy.clone();
        editor.updates.set_waker(std::sync::Arc::new(move || {
            // The loop is gone once the window has closed, which is an ordinary
            // way for a check still in flight to end. Nothing to do about it.
            let _ = updates_proxy.send_event(Wake);
        }));
        // The autosave answers off the main thread too, and for the same reason
        // needs a way to say so: a tab's dot coming off is a frame nothing else
        // would ask for.
        editor.autosave.set_waker(std::sync::Arc::new(move || {
            let _ = proxy.send_event(Wake);
        }));
        Self {
            gfx: None,
            proxy: keep,
            editor,
            modifiers: ModifiersState::default(),
            applied_theme: None,
            bindings: shortcuts::defaults(),
            repaint_at: None,
            queued_file_command: None,
            was_obscured: false,
            put_down_at: None,
            sysclip: sysclip::Board::default(),
            picked_at: None,
            lift_notice: LiftNotice::default(),
            opening,
        }
    }

    /// Finish the current stroke: capture undo state, bake it into the layer.
    ///
    /// The layer is untouched until this point, so reading it here captures
    /// exactly the pre-stroke pixels the undo stack needs.
    fn finish_stroke(&mut self) {
        let id = self.editor.session.active_id();
        let Some(gfx) = self.gfx.as_mut() else { return };
        let Some(canvas) = gfx.canvases.get_mut(&id) else {
            return;
        };
        if !self.editor.stroke.is_active() {
            return;
        }

        let bounds = self.editor.stroke.bounds();
        let dab_style = DabStyle {
            // The style the stroke was begun with, not a fresh reading. It is
            // the same snapshot the preview and the commit are handed, so the
            // dab pipeline and `StrokeStyle::per_dab_color` cannot disagree
            // about whether a colour was recorded — the thing that has to hold
            // for every frame of a stroke. It is also where a coloured *stamp*
            // joins pickup and colour modulation, which `StrokeBuilder` cannot
            // see because a tip is a name the editor resolves.
            per_dab_color: self.editor.stroke_style.per_dab_color,
            build_up: self.editor.stroke.builds_up(),
        };
        self.editor.stroke.end();
        self.editor.interaction = Interaction::Idle;

        // Any smudge sample still in flight belongs to the stroke that is
        // ending. Letting one arrive during the next stroke would smear it with
        // a colour picked up somewhere else entirely.
        canvas.reset_probes();

        let mut enc = gfx
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("finish-stroke"),
            });

        // Dabs produced since the last frame are still queued — pointer events
        // arrive far faster than frames. They have to reach the scratch texture
        // before it is committed, or the tail of the stroke is left behind: it
        // reappears as a live preview on the next frame (the stroke "hangs"),
        // and then gets baked in by the *next* stroke's commit, wearing that
        // stroke's colour and opacity.
        let tail: Vec<Dab> = self.editor.stroke.drain_pending().collect();
        if !tail.is_empty() {
            canvas.begin_frame();
            canvas.draw_dabs(&gfx.gpu.device, &gfx.gpu.queue, &mut enc, &tail, dab_style);
        }

        let Some(rect) = bounds.to_pixels_clamped(self.editor.doc.size) else {
            // Stroke fell entirely outside the canvas — nothing to commit, but
            // the scratch surface may still hold dabs.
            canvas.clear_stroke(&gfx.gpu.device, &mut enc);
            gfx.gpu.queue.submit(Some(enc.finish()));
            return;
        };

        let slot = self.editor.stroke_slot;

        // The parts of that rectangle the dabs actually reached. A stroke's
        // bounding box is a dreadful description of a diagonal — 381 MB to
        // record a few million pixels on a 10000² canvas — so the patch and the
        // commit are both cut to these, and to the *same* ones: what is
        // committed and what was captured have to be the same pixels or an undo
        // does not undo.
        let pieces = self.editor.stroke.damage().pieces(rect);

        // Capture undo state first. The readback submits and blocks on its own
        // encoder, so it observes the layer before `enc` commits anything.
        let before = canvas.read_layer_pieces(&gfx.gpu.device, &gfx.gpu.queue, slot, &pieces);
        let captured = pieces
            .iter()
            .zip(before)
            .map(|(rect, bytes)| PatchPiece::new(*rect, bytes))
            .collect();
        // Labelled from the *snapshotted* style rather than from the brush in
        // hand, for the same reason the commit is: switching tool mid-stroke
        // must not change what the stroke that is ending turns out to have
        // been, in the history list any more than on the canvas.
        self.editor.history.record(Edit::new(
            EditKind::for_mode(self.editor.stroke_style.mode),
            PixelPatch::from_pieces(rect, slot, captured),
        ));

        canvas.commit_stroke(
            &gfx.gpu.device,
            &gfx.gpu.queue,
            &mut enc,
            slot,
            rect,
            &pieces,
            self.editor.stroke_style,
        );
        gfx.gpu.queue.submit(Some(enc.finish()));
        // Something is now on the canvas that closing the tab would lose.
        self.editor.mark_modified();
    }

    /// Throw the in-progress stroke away without touching the layer.
    ///
    /// Used when a gesture turns out not to be a stroke — a second finger
    /// landing means the user meant to pinch, and the stray dab from the first
    /// finger should never reach the canvas or the undo stack.
    fn cancel_stroke(&mut self) {
        let id = self.editor.session.active_id();
        let Some(gfx) = self.gfx.as_mut() else { return };
        let Some(canvas) = gfx.canvases.get_mut(&id) else {
            return;
        };
        if !self.editor.stroke.is_active() {
            return;
        }
        self.editor.stroke.end();
        // Unlike a normal finish, these are dropped rather than flushed — the
        // whole point is that nothing from this gesture reaches the canvas.
        self.editor.stroke.clear_pending();
        canvas.reset_probes();
        self.editor.interaction = Interaction::Idle;

        let mut enc = gfx
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("cancel-stroke"),
            });
        canvas.clear_stroke(&gfx.gpu.device, &mut enc);
        gfx.gpu.queue.submit(Some(enc.finish()));
    }

    /// Begin a stroke, guaranteeing the scratch surface starts empty and the
    /// right brush tip is bound.
    ///
    /// Every path that ends a stroke already clears the scratch, so that half is
    /// belt-and-braces — but stale coverage leaking into a new stroke is
    /// precisely the failure this module has already been bitten by, and it
    /// presents as a mystery colour change rather than as anything obvious.
    ///
    /// The tip is bound here and nowhere else. The dab pass binds one tip for
    /// the whole pass, so a thousand tipped dabs are still one draw call;
    /// changing it mid-stroke would restamp what is already in the scratch under
    /// a new shape. Between strokes is the only safe moment, and this is it.
    fn start_stroke(&mut self, point: InputPoint) {
        // A locked layer refuses here, once, inside `begin_stroke` — every
        // route to a stroke passes through it. Nothing below runs, so the
        // pointer goes on producing move events that reach a stroke builder
        // that was never begun and does nothing with them.
        if !self.editor.begin_stroke(point) {
            return;
        }

        let id = self.editor.session.active_id();
        let tip = self.editor.tip.clone();
        if let Some(gfx) = self.gfx.as_mut()
            && let Some(canvas) = gfx.canvases.get_mut(&id)
        {
            // Cheap when the brush has not changed: `set_tip` compares the mask
            // by identity and returns without touching the GPU.
            //
            // Whether the tip's *own* colour is stamped is decided in
            // `begin_stroke`, above, and handed over rather than re-derived —
            // it is the same answer `StrokeStyle::per_dab_color` was built
            // from, and the two must not be able to disagree. An eraser and a
            // stroke on a mask both say no.
            canvas.set_tip(
                &gfx.gpu.device,
                &gfx.gpu.queue,
                tip,
                self.editor.stroke_stamps_colour,
            );

            // The selection, on exactly the same footing and for the same
            // reasons: one binding covers a whole dab pass, and a selection
            // changed mid-stroke would leave the coverage already in the
            // scratch clipped by one that has gone. Compared by `Arc`
            // identity, so an unchanged selection costs a pointer comparison —
            // and this is also what re-binds it after a tab switch, where the
            // renderer is a different object.
            let selection = self.editor.selection.clone();
            canvas.set_selection(&gfx.gpu.device, &gfx.gpu.queue, selection);

            // The paper, on the same footing and for the same reasons: one
            // binding per pass, changed only between strokes. Read off the
            // *snapshotted* brush, so changing the Texture sliders mid-stroke
            // cannot re-texture the half already painted.
            // Which tile is `Editor::paper_tile`'s answer and nobody else's:
            // the brush may name one out of the user's library, in which case
            // `grain_pattern` says nothing about it. A name that resolves to
            // nothing binds no grain, which is the exact identity.
            let grain = self.editor.stroke.grain().and_then(|(strength, scale)| {
                self.editor.paper_tile().map(|tile| (tile, strength, scale))
            });
            canvas.set_grain(&gfx.gpu.device, &gfx.gpu.queue, grain);

            let mut enc = gfx
                .gpu
                .device
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("begin-stroke"),
                });
            canvas.clear_stroke(&gfx.gpu.device, &mut enc);
            gfx.gpu.queue.submit(Some(enc.finish()));
        }
    }

    /// Step one entry backwards, and answer whether one was actually spent.
    ///
    /// The `bool` is `jump_history`'s: a jump is a count of single steps, so a
    /// step that refuses has to stop the loop rather than let it spend the
    /// remaining count raising the same notice over and over.
    ///
    /// **A step is gated twice, and the two are different questions rather than
    /// two spellings of one.** [`App::settle_step`] runs *before* the entry
    /// leaves the stack and answers everything knowable in advance — a locked
    /// stack, and the settling a flip needs — which is what lets it raise a
    /// notice and disable the Edit menu's rows. It structurally cannot answer
    /// the other one: whether the card will find room for a flip's atlas growth
    /// and its scratch is not knowable until the device is asked. So `reverse`
    /// answers a `Result`, and an `Err` puts the entry back on the stack it came
    /// from. Two gates that could disagree would be the defect; these two cannot
    /// overlap, because neither can answer the other's question.
    fn undo(&mut self) -> bool {
        // Put the floating picture down first. Undo writes straight into the
        // layer, and a preview standing in front of it would go on showing the
        // state the undo just replaced — and would then commit back over it.
        // Here rather than at the call sites: the keyboard, the History
        // module's rows and `jump_history` all reach this, and one of the three
        // would have been forgotten.
        self.finish_transform();
        if !self.canvas_is_ready() {
            return false;
        }
        // **Before the entry is taken, never after.** See `settle_step`.
        if !self.settle_step(self.editor.undo_gate(), "undone") {
            return false;
        }
        // The history is the live document's own, so this can only ever undo
        // work done on the canvas the user is looking at.
        let Some(edit) = self.editor.history.take_undo() else {
            return false;
        };
        match self.reverse(edit.kind, edit.body) {
            // The label and the time travel with the entry rather than being
            // recomputed, so an undone stroke keeps its name and the moment it
            // was painted on the far side of the cursor — the list neither
            // renumbers nor re-times itself as it is stepped through.
            Ok(inverse) => {
                self.editor
                    .history
                    .push_redo(Edit::made_at(edit.kind, edit.at, inverse));
                self.editor.mark_modified();
                true
            }
            // **Nothing happened, so the entry goes back where it came from.**
            // `push_undo` rather than `push_redo` is the whole of it: the cursor
            // must not move past an edit that was not carried out, because every
            // entry older than a flip was recorded in the opposite orientation
            // and the next step would write its patch back mirrored. See
            // `reverse`, and `settle_step` for the refusals that never reach
            // here at all.
            Err(unchanged) => {
                self.editor
                    .history
                    .push_undo(Edit::made_at(edit.kind, edit.at, unchanged));
                false
            }
        }
    }

    /// [`App::undo`]'s twin. Answers whether an entry was spent, for the same
    /// reason.
    fn redo(&mut self) -> bool {
        self.finish_transform();
        if !self.canvas_is_ready() {
            return false;
        }
        if !self.settle_step(self.editor.redo_gate(), "put back") {
            return false;
        }
        let Some(edit) = self.editor.history.take_redo() else {
            return false;
        };
        match self.reverse(edit.kind, edit.body) {
            Ok(inverse) => {
                self.editor
                    .history
                    .push_undo(Edit::made_at(edit.kind, edit.at, inverse));
                self.editor.mark_modified();
                true
            }
            Err(unchanged) => {
                self.editor
                    .history
                    .push_redo(Edit::made_at(edit.kind, edit.at, unchanged));
                false
            }
        }
    }

    /// Make the document quiet enough for the step the gate describes, and
    /// answer whether the step may go ahead at all.
    ///
    /// **This runs before the entry leaves the stack**, and that ordering is the
    /// whole of the fix it exists for. A refused step that had already spent its
    /// entry leaves a history claiming a flip was undone over a canvas still in
    /// the flipped orientation, and the *next* step back then writes a patch
    /// recorded before the flip into pixels that are now mirrored — a rectangle
    /// of the old picture landing the wrong way round, in one entry, which redo
    /// cannot take back because the redo patch was captured from the damage.
    ///
    /// The two things a flip settles are exactly the two `flip_canvas` settles,
    /// and for its reasons: the stroke scratch is not mirrored with the layers,
    /// so one in flight would commit unmirrored over a flipped picture; and a
    /// capture part-way through would assemble a file out of layers that were
    /// mirrored and layers that were not. `flip_layers` cancels the renderer's
    /// half of that, `stop_autosave_of` the scheduler's.
    ///
    /// **The settling is deliberately after the refusal.** Committing somebody's
    /// live stroke as a side effect of a keystroke that then does nothing would
    /// be a worse answer than the inertness it is meant to explain.
    ///
    /// **And `take_undo` may then hand back a different entry than the gate was
    /// asked about**, because `finish_stroke` records one. That is correct
    /// rather than tolerated: the artist painted and then pressed Ctrl+Z, so the
    /// newest edit is the stroke and the newest edit is what a step back takes.
    /// The flip is still there, reached by the next press, and re-gated then.
    ///
    /// **On the redo path the flip is not still there, and this used to claim it
    /// was.** `History::record` drains the redo stack, as any new edit does. So
    /// a live stroke with a flip next in the redo direction ends: the stroke
    /// commits, the redo stack goes, `take_redo` answers `None` and this returns
    /// with nothing put back. That is the ordinary rule — painting invalidates
    /// redo, and the stroke was live *before* the key was pressed, so it is what
    /// lifting the pen and pressing Ctrl+Y would have given — but it is not what
    /// the paragraph above says, and a reader would have relied on it. (The
    /// alternative before this change was worse: the flip was redone while an
    /// unmirrored scratch still stood.) A patch larger than the whole budget can
    /// evict the flip on the *undo* side too, which is the second way "still
    /// there" is not universal; history and picture still agree, so it costs
    /// reach rather than correctness.
    ///
    /// `step` names what did not happen, for the notice: "undone" or "put back".
    ///
    /// **Nothing in this crate's tests reaches this function, and that was
    /// demonstrated rather than assumed.** `UmberApp` holds a `winit::Window`
    /// and a `wgpu::Surface`, so it cannot be built headlessly — the gap
    /// `every_reason_a_paste_is_refused_has_a_finished_sentence` already
    /// records for `begin_float`. Three mutations were run and all 812 tests
    /// stayed green: deleting the call to this from `undo`, deleting the
    /// settling arm's two lines, and handing the redo path `"undone"`. What
    /// covers the parts that *can* be covered is named where each lives —
    /// `Editor::undo_gate`'s guard for the rule,
    /// `ui::tests::the_edit_menus_history_rows_go_dead_when_a_lock_refuses_the_
    /// flip` for the panel, `flip_step_refusal`'s guard for the sentences, and
    /// `mirror_document`'s `#[must_use]` for the one defect that used to live
    /// in `reverse`. The ordering here is not among them.
    fn settle_step(&mut self, gate: StepGate, step: &'static str) -> bool {
        match gate {
            StepGate::Clear => true,
            StepGate::FlipRefused(why) => {
                // A notice rather than silence, and it is the *paste's*
                // precedent rather than the canvas press's: an undo is an
                // explicit command with one obvious outcome, where a press on
                // the canvas happens every time somebody puts the pen down. It
                // is one `Option` slot, so a held Ctrl+Z that auto-repeats
                // raises one box and not a pile of them — and the Edit menu's
                // rows are disabled to match, so this catches a keystroke
                // rather than being the only thing between a live control and a
                // dialog. See `ui::draw`.
                self.editor.notice = Some(flip_step_refusal(step, why));
                false
            }
            StepGate::SettleForFlip => {
                self.finish_stroke();
                let id = self.editor.session.active_id();
                self.stop_autosave_of(id);
                true
            }
        }
    }

    /// Does the document in front have GPU storage to be undone into?
    ///
    /// Asked *before* the entry is taken off the stack, because taking one and
    /// then finding there is nowhere to apply it would lose it.
    fn canvas_is_ready(&self) -> bool {
        let id = self.editor.session.active_id();
        self.gfx
            .as_ref()
            .is_some_and(|gfx| gfx.canvases.contains_key(&id))
    }

    /// Carry out one entry backwards, and return what putting it back would be.
    ///
    /// The two bodies reverse in genuinely different ways, and this is the one
    /// place that knows it:
    ///
    /// * A patch is swapped for the pixels it replaces, so the entry that goes
    ///   on the other stack holds what was there a moment ago.
    /// * A structural entry is swapped for the shape the stack has now, which
    ///   is the same move one level up and **touches no pixels at all**. A
    ///   layer this takes out of the stack travels inside the entry that goes
    ///   on the other stack, holding its texture slice, so nothing else can be
    ///   given that slice and every recorded patch naming it goes on meaning
    ///   the pixels it was captured from.
    /// * A flip is **its own inverse**, so it is carried out again and the
    ///   entry that goes on the other stack is the same nothing. This is what
    ///   the history's whole flip design rests on: no coordinate mapping, no
    ///   mirrored bytes, and every older patch reached with the canvas already
    ///   back in the orientation it was recorded in.
    /// * A text entry is a patch **and** the record the layer held, swapped
    ///   together. Restoring the pixels alone would leave the panel showing a
    ///   caption the picture does not have and, worse, the next save writing
    ///   that record beside those pixels with a fingerprint that agrees — see
    ///   [`EditBody::Text`].
    ///
    /// **`Err` is "nothing was carried out; put this back"**, and it is not
    /// tidiness. `mirror_document` can refuse — a locked layer, a document with
    /// no GPU storage, and since flips became fallible a card that will not find
    /// room — and this used to discard the answer, so the entry crossed to the
    /// other stack while the picture never moved. Every entry older than that
    /// flip was recorded in the *opposite* orientation, so the next step wrote
    /// its patch back mirrored: silent, unrecoverable damage, and exactly what
    /// `history::VERSION = 3` exists to prevent on the reading side. The lock
    /// route was live before any of this — the menu item is disabled on
    /// `any_locked` and the undo path never was, so flipping, locking a layer
    /// and pressing Ctrl+Z was enough.
    ///
    /// The other two arms already returned their body unchanged on failure and
    /// now say so in the type; `canvas_is_ready` still covers them, which is why
    /// nothing there could be observed to be wrong.
    fn reverse(&mut self, kind: EditKind, body: EditBody) -> Result<EditBody, EditBody> {
        match body {
            EditBody::Pixels(patch) => {
                let id = self.editor.session.active_id();
                let Some(gfx) = self.gfx.as_mut() else {
                    return Err(EditBody::Pixels(patch));
                };
                let Some(canvas) = gfx.canvases.get_mut(&id) else {
                    return Err(EditBody::Pixels(patch));
                };
                // The pieces of the patch, not its bounding box: swapping them
                // is what an undo *is*, and the pixels between them were never
                // touched.
                Ok(EditBody::Pixels(swap_patch(canvas, &gfx.gpu, &patch)))
            }
            EditBody::Structure(shape) => {
                let back = self.editor.layers.restore_shape(*shape);
                // Stepping over an "Add mask" takes the slice away while the
                // switch still says Mask. `Editor::stroke_target` already falls
                // back to the layer, so nothing downstream sees an impossible
                // state; what this stops is the *control* showing one.
                if self.editor.layers.active_mask().is_none() {
                    self.editor.edit_target = umber_core::EditTarget::Layer;
                }
                Ok(EditBody::Structure(Box::new(back)))
            }
            EditBody::Flip => match kind.flip_axis() {
                // A flip is its own inverse, so what goes on the other stack is
                // the same nothing — but only where the mirror actually
                // happened.
                //
                // **This arm carried a `debug_assert!(mirrored)` and it could
                // not survive the flip becoming refusable.** The assertion was
                // right when it was written: `settle_step` asks the gate before
                // the entry is taken, and every refusal `mirror_document` could
                // then produce — a locked stack, no GPU storage — is one the
                // gate or `canvas_is_ready` has already answered. A card that
                // will not find room for the atlas growth and the flip's scratch
                // is *not* answerable in advance, so it arrives here on an
                // ordinary out-of-memory. Keeping the assertion would abort a
                // debug build on a full card; keeping the `log::error!` beside
                // it would step the cursor past a flip that did not happen,
                // which is the damage both halves of this exist to prevent.
                Some(axis) if self.mirror_document(axis) => Ok(EditBody::Flip),
                Some(_) => Err(EditBody::Flip),
                // A `Flip` body whose kind names no axis is a state no writer
                // produces; putting it back rather than stepping over it is the
                // answer that cannot damage a document.
                None => Err(EditBody::Flip),
            },
            EditBody::Text { patch, was } => {
                // The record is found by the patch's **slot**, never by a
                // position recorded beside it: stack order is a `Vec` order and
                // a reorder between the edit and its undo would otherwise put
                // the caption on whichever layer had moved into that row. A
                // slot never changes hands while a patch naming it is held —
                // that is what parking a deleted slice buys.
                // **The GPU is found before the record moves, not after.** The
                // whole point of this arm is that the two cannot come apart, so
                // an early return between them would be this arm's own failure.
                // `undo` and `redo` ask `canvas_is_ready` before taking the
                // entry, so neither of these can fire today — which is a reason
                // to write the order down rather than to rely on it.
                let id = self.editor.session.active_id();
                let Some(gfx) = self.gfx.as_mut() else {
                    return Err(EditBody::Text { patch, was });
                };
                if !gfx.canvases.contains_key(&id) {
                    return Err(EditBody::Text { patch, was });
                }
                let held = swap_text_at_slot(&mut self.editor.layers, patch.slot, was);
                let gfx = self.gfx.as_mut().expect("checked a line ago");
                let canvas = gfx.canvases.get_mut(&id).expect("checked a line ago");
                Ok(EditBody::Text {
                    patch: swap_patch(canvas, &gfx.gpu, &patch),
                    was: held,
                })
            }
            // The record is swapped by **slot**, for the reason the text arm
            // above is, and there is no GPU work: the layer's pixels are drawn
            // from the record, and whoever redraws them is the caller's. `Err`
            // hands the record back when no layer holds the slot, so a refused
            // step loses nothing.
            EditBody::Vector { slot, was } => reverse_vector(&mut self.editor.layers, slot, was),
        }
    }

    /// Mirror every layer's pixels, and everything on the document that carries a
    /// direction with them — the selection and every effect's lighting, both
    /// through `Editor::flip_canvas`.
    ///
    /// The one route, shared by the command and by stepping over it in either
    /// direction — a flip is its own inverse, so a second implementation for
    /// the undo would be a second thing to keep exact.
    ///
    /// Returns false when nothing at all was mirrored — a locked layer, no GPU
    /// storage, or a card that would not find room for the flip — in which case
    /// the caller must not record an entry saying otherwise, nor spend one.
    ///
    /// **`#[must_use]` is not decoration here, and it is the only guard
    /// available.** Ignoring this answer is the defect this function's own docs
    /// already warned against and its undo caller committed anyway: a discarded
    /// `false` is a history that has moved while the picture has not. Driving
    /// this from a test needs an `UmberApp`, which needs a window, so the
    /// compiler is what is left — with the attribute that call does not compile,
    /// and CI builds with `-D warnings`, so it cannot come back as a warning
    /// somebody scrolls past. Demonstrated by mutation: write
    /// `self.mirror_document(axis);` on its own and the build stops.
    ///
    /// It is the `#[must_use] fn forget_all` idiom one crate over, applied where
    /// the value being given up is a *refusal* rather than a resource.
    #[must_use]
    fn mirror_document(&mut self, axis: umber_core::FlipAxis) -> bool {
        // **The one gate a lock has on the flip**, on the way out as well as on
        // the way back, since undoing a flip comes through here too. Refused
        // *whole* rather than applied to the unlocked layers: a picture with
        // some layers mirrored and some not is one that was never on screen,
        // and a flip that half happened cannot be undone by flipping again,
        // which is the entire reason it stores no pixels.
        //
        // Read through `Editor::flip_refusal`, which is also what
        // disables the Image menu's two flip rows and the Edit menu's Undo and
        // Redo, so no control can offer a flip this will then decline. This
        // stays as the gate rather than becoming an assertion about the
        // callers: it is the last thing between a keystroke and the GPU.
        //
        // **It raises no notice of its own**, and that is `settle_step`'s job
        // rather than an omission: the undo path reaches this through a gate
        // that has already said "undone" or "put back", and a second box here
        // would be two dialogs for one keystroke.
        //
        // A record from a newer Umber refuses it here too, through the same
        // reading (`Editor::flip_refusal`): those paths cannot be mirrored, and
        // a flip that carried every pixel and left them behind is a document
        // the build that wrote them would open wrong.
        if self.editor.flip_refusal().is_some() {
            return false;
        }
        // Masks are slices too, and a mask that stayed put while its layer
        // mirrored would hide the wrong half of it.
        let slots: Vec<u32> = self
            .editor
            .layers
            .layers()
            .iter()
            .flat_map(|l| [l.slot(), l.mask()])
            .flatten()
            .collect();
        let id = self.editor.session.active_id();
        let Some(gfx) = self.gfx.as_mut() else {
            return false;
        };
        let Some(canvas) = gfx.canvases.get_mut(&id) else {
            return false;
        };
        // **The one place a flip can be refused, and it must answer `false`.**
        // A flip stores no pixels: its undo entry *is* another flip, so an entry
        // recorded for a flip that did not happen would mirror the picture the
        // first time somebody stepped over it. `flip_layers` guarantees a
        // refusal changed nothing, so returning here leaves the document exactly
        // as it was — and both undo directions come through this function, so a
        // refusal while stepping back leaves the history where it is rather than
        // half applied.
        if let Err(refused) = canvas.flip_layers(&gfx.gpu.device, &gfx.gpu.queue, &slots, axis) {
            // **Two refusals, because only one of them is the card's.**
            // Collapsing them would tell somebody whose card was never asked to
            // close other applications, which is the wrong-bound refusal
            // `check_bounds` was split apart to stop. `PageRefusal` already
            // makes the distinction for the effect bake.
            self.editor.notice = Some(match refused {
                umber_render::PageRefusal::Device(refused) => vram::flip_refused(&refused),
                umber_render::PageRefusal::Ceiling => vram::flip_at_ceiling(),
            });
            return false;
        }
        self.editor.flip_canvas(axis);
        true
    }

    /// Mirror the whole document, and record it.
    ///
    /// Photoshop's Image ▸ Flip Canvas: the pixels of every layer, not the
    /// view. The canvas size is unchanged, which is exactly why this does not
    /// clear the undo history the way a resize does — every patch already in it
    /// is a rectangle of a canvas that still exists, and the entry recorded
    /// here is what puts the orientation back before any of them is reached.
    fn flip_canvas(&mut self, axis: umber_core::FlipAxis) {
        // The floating pixels are in no layer, so they would not be mirrored
        // with the picture and would then be put down in the place they were
        // dragged to before the flip. Put them down first, as every path that
        // leaves the document behind does.
        self.finish_transform();
        // The scratch surface is not mirrored either, so a stroke still in
        // flight would commit unmirrored over a flipped picture.
        self.finish_stroke();

        // An explicit command with one outcome, so a refusal says so, which
        // is the paste's precedent rather than the canvas press's. The menu
        // rows are disabled to match, so this catches a keystroke.
        // `mirror_document` stays silent itself because the undo path has
        // already said "undone" or "put back" by the time it gets there.
        if let Some(why) = self.editor.flip_refusal() {
            self.editor.notice = Some(flip_refusal_notice(why));
            return;
        }
        if !self.mirror_document(axis) {
            return;
        }
        // A capture part-way through would assemble a file out of layers that
        // were mirrored and layers that were not. `flip_layers` cancels the
        // renderer's half; this is the scheduler's.
        //
        // **After the mirror, not before**, since the flip became refusable.
        // `flip_layers` reorders its own side so a refusal touches nothing, and
        // cancelling the scheduler's half up here would have made a refused flip
        // throw away a capture in flight anyway — recoverable, because `collect`
        // settles every canvas, but a restarted readback for a command that did
        // not happen. Nothing between here and the mirror can start one: this is
        // all inside one frame's event handling.
        self.stop_autosave_of(self.editor.session.active_id());
        // No pixels: undoing this is flipping again. See
        // `umber_core::history::EditBody`.
        self.editor
            .history
            .record(Edit::new(EditKind::for_axis(axis), EditBody::Flip));
        self.editor.mark_modified();
        self.request_redraw();
    }

    // --- the transform tool -------------------------------------------------

    /// Which layer slice the composite pass must be shown a preview slice for
    /// instead, if a transform is floating over the document in front.
    ///
    /// One call rather than a field, because the answer is the renderer's and a
    /// second copy of it could go stale — a resize or a tab switch ends a float
    /// on the renderer's side.
    fn float_preview(&self) -> Option<(u32, u32)> {
        let id = self.editor.session.active_id();
        self.gfx.as_ref()?.canvases.get(&id)?.float_preview()
    }

    /// The draw list, with this document's layer effects baked and spliced in.
    ///
    /// **Every path that composites has to use this and not
    /// `Editor::layer_draws`**, and that is the rule the composite pass's own
    /// reuse already lives by: `export_rgba`, `pick_colour`, `probe_canvas` and
    /// the autosave's capture share one shader precisely so that none of them can
    /// differ from the screen, and handing three of them a draw list the fourth
    /// does not use gives that away without touching a line of WGSL. It shipped
    /// that way for one commit — the screen and the autosave preview carried the
    /// effects and every exported PNG, the ORA's `mergedimage.png` and the
    /// eyedropper did not, which is the asymmetry `docformat`'s own notes call
    /// worse than losing them everywhere: "losing something every time is a bug
    /// somebody reports; losing it sometimes is one they doubt themselves over".
    ///
    /// Its own encoder, submitted here, because the paths that want it do not all
    /// have one — `export_rgba` and `pick_colour` build theirs inside. A bake is a
    /// comparison and a `Vec` where nothing is stale, which for a document with no
    /// effects is always.
    ///
    /// **`render` deliberately does not use this**, and calls `bake_effects`
    /// directly instead. It has an encoder already, and the bake has to go into
    /// *that* one so that the ordering against the composite is the encoder's
    /// rather than two submissions' — the same reason `draw_float` writes the
    /// preview slice into the frame's encoder. It also needs the mapped active
    /// draw index back, which this throws away because no other caller has a
    /// stroke in flight to preview.
    ///
    /// `None` where there is no renderer, so there are no pixels to composite
    /// either.
    fn baked_draws(&mut self, float: Option<(u32, u32)>) -> Option<Vec<LayerDraw>> {
        let id = self.editor.session.active_id();
        let base = self.editor.effect_slot_base();
        let stack = self.editor.effected_draws(float);
        let frame = EffectFrame {
            active_index: self.editor.active_draw_index(),
            stroke: self.editor.stroke_style,
            stroke_live: self.editor.stroke.is_active(),
        };
        bake_stack(self.gfx.as_mut()?, id, base, &stack, frame)
    }

    /// What a lift's notice is about: this document, its active layer and the
    /// tool in hand. See [`LiftNotice`].
    fn lift_key(&self) -> LiftKey {
        let layers = &self.editor.layers;
        LiftKey {
            document: self.editor.session.active_id(),
            layer: layers.get(layers.active_index()).map(|l| l.id()),
            tool: self.editor.ui.tool,
        }
    }

    /// Everything a float needs from the GPU, in one place.
    ///
    /// `pixels` is `Some` for a paste and `None` for a lift out of the layer;
    /// that is also what decides whether the commit has a hole to restore.
    /// Returns false when there was no room, which is when the layer stack is
    /// already using every slice the composite shader's array has.
    fn begin_float(&mut self, rect: PixelRect, pixels: Option<&[u8]>) -> bool {
        // **The one gate the transform tool has, and it asks one question.** A
        // lift and a paste both come through here, so neither needs a check of
        // its own — and neither does the drag, the commit or the flip buttons,
        // because without a float there is nothing for any of them to act on.
        //
        // `LayerStack::refusal_at` is that question. The lock and the folder
        // used to be two tests here and text would have been a third, which is
        // the arrangement that gate exists to replace: one call, one answer, and
        // the interface can say *which*.
        //
        // A *paste* says so and a lift does not, with one exception: a lift on
        // a vector layer, which has no pixels to take and would otherwise do
        // nothing at all with nothing said (`float_refusal_notice`). That is
        // not an inconsistency either, but read the rest first:
        // a paste is an explicit command with one obvious outcome, where a
        // press on the canvas with the transform tool in hand happens every
        // time somebody puts the pen down. A notice raised by that would be a
        // dialog appearing over the canvas repeatedly, which is the failure the
        // autosave's "say it once" rule is about.
        //
        // `EditTarget::Layer` and never the strip's setting: a float is pixels
        // in the layer's own slice whatever the Layers panel is pointed at.
        //
        // **Text refuses a paste and lets a lift through**, which is the one
        // asymmetry here and it is the same shape as the mask's. A paste puts
        // *other* pixels over a caption and leaves the record naming a picture
        // it did not make; a lift moves the caption's own pixels, and
        // `finish_transform` takes the record off with them, into the undo
        // entry, so the two never disagree. Refusing the lift instead would
        // mean a placed caption could never be moved at all, which is a
        // capability this build had before text layers existed.
        let refusal = self
            .editor
            .layers
            .active_refusal(umber_core::EditTarget::Layer)
            .filter(|why| pixels.is_some() || *why != EditRefusal::Text);
        if let Some(why) = refusal {
            // A paste always says so. A lift says so once per layer, tool and
            // document (`LiftNotice`), or every press of the pen on a vector
            // layer would raise the same dialog over the canvas again.
            if let Some(notice) = float_refusal_notice(why, pixels.is_some())
                && (pixels.is_some() || self.lift_notice.due(self.lift_key()))
            {
                self.editor.notice = Some(notice);
            }
            return false;
        }
        // The gate above has already refused a folder and a missing entry, so
        // this is `Some`. Read rather than unwrapped, because a gate and an
        // assumption about a gate are different things.
        let Some(slot) = self.editor.layers.active_slot() else {
            return false;
        };
        // The preview takes the slice one past the highest one claimed, which
        // is above every parked slice by construction — so a float can never be
        // rendered into a deleted layer's pixels. That also means a history
        // holding parked layers pushes the number up, and this release is what
        // stops an ordinary session of adding and deleting walking it to the
        // ceiling and refusing every transform from then on.
        //
        // `free_headroom` and not `free_a_slot`: what a preview needs is a
        // slice *above everything*, which a pool holding a gap in the middle
        // does not have even though it can hand one out. Eager rather than
        // after a refusal, unlike the two above, because the refusal it exists
        // to prevent is the only one left by this point — the lock and the
        // folder are already answered above.
        self.free_headroom();
        let reserved = self.editor.layers.slot_capacity_needed();
        // A lift is clipped by the selection; a paste puts down exactly what it
        // was given, having been masked when it was copied.
        let mask = pixels
            .is_none()
            .then(|| self.editor.selection.clone())
            .flatten();
        let id = self.editor.session.active_id();

        let started = {
            let Some(gfx) = self.gfx.as_mut() else {
                return false;
            };
            let Some(canvas) = gfx.canvases.get_mut(&id) else {
                return false;
            };
            canvas
                .begin_float(
                    &gfx.gpu.device,
                    &gfx.gpu.queue,
                    reserved,
                    &FloatSource {
                        slot,
                        rect,
                        pixels,
                        mask: mask.as_deref(),
                    },
                )
                .is_some()
        };
        if !started {
            self.editor.notice = Some(Notice {
                title: "Nothing was picked up".to_string(),
                // **Not "delete a layer".** That used to free a slice and now
                // parks one, in the undo entry that could put the layer back —
                // so the advice would have made the refusal worse, which is the
                // shape of lying control this project refuses everywhere. What
                // does free them is what got here: the history has already
                // given up every entry it could, so the only slices left are
                // ones the live stack is using.
                // Nothing here promises a remedy that may not work. The earlier
                // wording said "deleting a layer will free one", which stopped
                // being true the day a delete started parking its slice in the
                // undo entry; a later draft promised a second try, which is
                // only true when the slice that comes free happens to be the
                // one at the top of the range.
                lines: vec![
                    // No figure: it used to say "of 129", and the ceiling now
                    // carries headroom for effect slices, so a count naming it
                    // is a number the painter cannot check against anything on
                    // screen.
                    //
                    // And no "fewer layers, or fewer masks", which is what this
                    // said until the comment above was read against it. That is
                    // precisely the remedy that does not work — a delete and a
                    // `remove_mask` both *park* the slice — so it was the
                    // control-that-lies this project refuses, in the one place
                    // somebody is already stuck. Reopening genuinely works: the
                    // stack is rebuilt from a fresh pool and the numbering
                    // packs back down from zero.
                    //
                    // **And it names what that costs**, because it costs
                    // something: `SaveHistory::new` skips structural entries,
                    // which are exactly the ones holding parked slices, so the
                    // reopened document cannot undo the deletes that got it
                    // here. An advice that works and quietly throws away undo
                    // history is the same class of failure as one that does
                    // not work — the artist has to be able to weigh it.
                    "A transform needs a spare texture slice to preview into, and \
                     this document is using every one Umber has. Saving and \
                     reopening the document will pack them back down, though \
                     deleted layers cannot be brought back afterwards."
                        .to_string(),
                ],
            });
            return false;
        }
        // Cleared as the float is installed, which is the one write that keeps
        // it in step: a placement the artist abandoned must not leave a record
        // for the next paste's commit to write onto a layer it did not set.
        // `place_text` fills it immediately after this returns.
        self.editor.float_text = None;
        self.editor.float = Some(Floating {
            xf: Transform::identity(rect),
            slot,
            lifted: pixels.is_none(),
            drag: None,
            // Nothing here made a layer. A text placement that did fills this in
            // immediately afterwards, exactly as it fills `float_text` in — and
            // this line is that field's guarantee applied to the other half: a
            // float installed by any other route cannot inherit an abandoned
            // placement's claim on somebody's layer.
            made: None,
        });
        true
    }

    /// A press on the canvas with the transform tool in hand.
    ///
    /// With no float up, a press inside the region picks it up and the same
    /// press starts dragging it — one gesture, as it would be with any other
    /// tool. With one up, a *click* outside the box puts the pixels down; the
    /// next press picks up again.
    ///
    /// "Outside the box" is also where a rotation is grabbed, and the two are
    /// the same press. Which it was is settled at the release, by whether the
    /// pointer travelled — see [`PUT_DOWN_SLOP`]. That is why this cannot be
    /// decided in `umber-core`: `Transform::grab` sees one position, and the
    /// difference between a click and a drag is not in it.
    fn transform_press(&mut self, screen: Vec2) {
        let doc = self.editor.screen_to_doc(screen);
        self.put_down_at = None;
        // Points of a path chosen on a vector layer: the box round them is
        // the Path tool's, and so are the move and the release that follow.
        // Asked before the float's own press, and it answers false whenever a
        // float is up, so pixels being transformed are never passed over.
        if self.editor.path_box_press(doc) {
            self.editor.interaction = Interaction::Pathing;
            return;
        }
        if self.editor.float.is_some() {
            // `Handle::Rotate` is returned for outside the quad and nowhere
            // else, so this needs no second geometry test of its own.
            if self.editor.transform_press(doc) == Some(umber_core::Handle::Rotate) {
                self.put_down_at = Some(screen);
            }
            return;
        }
        if !self.editor.transform_would_grab(doc) {
            return;
        }
        // A stroke still in flight belongs to the layer this is about to lift
        // out of, and would otherwise be baked in underneath the hole.
        //
        // `pointer_pressed` has already finished it on the one route that
        // reaches here today — `gesture::supersedes_stroke` answers true for
        // `Press::Transform` — so this is a no-op on that path. It stays
        // because the rule it states is `begin_float`'s and not the pointer's:
        // no float may be lifted with a stroke in flight, whatever route got
        // here. Delete the other one, not this one.
        self.finish_stroke();
        let rect = self.editor.transform_region();
        if self.begin_float(rect, None) {
            self.editor.transform_press(doc);
        }
    }

    /// Put the floating pixels down, recording the edit.
    ///
    /// The undo patch is captured here rather than when the pixels were picked
    /// up, for exactly the reason `finish_stroke`'s is: the layer is untouched
    /// until this moment, so reading it now yields the pre-transform pixels —
    /// and only now is the damaged rectangle known.
    fn finish_transform(&mut self) {
        // Whatever route got here — Enter, a tab switch, a save — there is no
        // box left for a pending put-down to be outside of.
        self.put_down_at = None;
        let Some(mut float) = self.editor.float.take() else {
            return;
        };
        let set_from = self.editor.float_text.take();
        let doc = self.editor.doc.size;
        let params = FloatParams {
            inverse: float.xf.inverse(),
            dest: float.xf.dest_rect(doc),
        };
        // A lift that never moved puts back exactly what it took, so there is
        // nothing to write and nothing to name in the history. A *paste* is
        // never in that case even at identity: its pixels were not there
        // before.
        let unchanged = float.lifted && float.xf.is_identity();
        let damage = float.xf.damage(doc, float.lifted).filter(|_| !unchanged);

        let id = self.editor.session.active_id();
        // **The three ways out that write nothing, gathered before the renderer
        // is borrowed.** They were three early returns, and each of them is now
        // also the moment a placement's own layer has to be given back: a block
        // dragged entirely off the canvas has no damage, and a document with no
        // graphics has nowhere for the commit to go. Leaving the layer on either
        // path leaves an add with no entry that could undo it, which is the one
        // outcome worse than the empty layer itself. Gathered here rather than
        // repeated at each because the third would have been the one forgotten.
        let nowhere = damage.is_none()
            || !self
                .gfx
                .as_ref()
                .is_some_and(|gfx| gfx.canvases.contains_key(&id));
        if nowhere {
            self.editor.unmake_layer(float.made.take());
            if let Some(gfx) = self.gfx.as_mut()
                && let Some(canvas) = gfx.canvases.get_mut(&id)
            {
                canvas.end_float(&gfx.gpu.queue);
            }
            return;
        }
        let (Some(gfx), Some(damage)) = (self.gfx.as_mut(), damage) else {
            return;
        };
        let Some(canvas) = gfx.canvases.get_mut(&id) else {
            return;
        };

        // **A placement onto a layer it made itself is undone by taking that
        // layer back out**, which is one entry for one thing the artist did and
        // is what makes "text you placed is text you can edit" hold rather than
        // depend on where the click landed.
        //
        // It needs no patch and no readback at all: removing the layer removes
        // its pixels, because a `ShapeEntry::Gone` carries the whole layer and
        // its slice, so redoing hands back the very texels the commit is about
        // to write. That is not an optimisation of the patch path, it is the
        // absence of one — a full-canvas caption on a 10000² document would be
        // 400 MB of patch and a blocking read at the moment the artist lets go.
        //
        // **Taken here and recorded below, once the commit is certain.** The
        // `nowhere` gate above is the one return that can be reached with a
        // placement in hand, and it goes through `Editor::unmake_layer`; the two
        // `let ... else` returns between it and here are **unreachable** while
        // `nowhere` is false, because it is built from exactly the readings they
        // test. Said out loud rather than relied on quietly, since what a
        // record-then-give-up would leave behind has changed: it used to be a
        // layer plus the entry that removes it, and it would now be an orphan
        // with nothing to take it off. There is deliberately no such route, and
        // that is what lets Escape cost the history nothing at all. See
        // `crate::editor::MadeLayer::before`.
        let made = float.made.take();
        let own_layer = made.is_some();

        // Blocks on the GPU, and is submitted on its own encoder so it observes
        // the layer before the commit below touches it. Once per gesture, at
        // pointer-up, exactly as a stroke's is. Skipped entirely for the case
        // above, which has nothing to put in a patch and knows what it landed on.
        let before = (!own_layer)
            .then(|| canvas.read_layer_rect(&gfx.gpu.device, &gfx.gpu.queue, float.slot, damage));
        // **A placement becomes a record only where it lands on nothing**, and
        // the reading is free: `before` is the pixels the commit is about to
        // write over, which for a paste is the destination rectangle alone.
        //
        // The rule is not fussiness. A record says "these pixels are this text",
        // and setting it again means clearing what the old text drew and drawing
        // the new — which needs the layer to hold nothing else there, because
        // alpha compositing is not invertible and there is no way back to what
        // was underneath. Placed over a picture, the record would be a promise
        // Update could only keep by destroying paint. Placed on nothing it is
        // exact, and `LayerStack::refusal_at` keeps it exact from then on.
        //
        // The layer's own form — sRGB with alpha premultiplied in linear space —
        // and alpha is the fourth byte. A zero there is the one value that
        // cannot be hiding a colour, whichever way the alpha is carried.
        //
        // A layer made for this placement is that case **by construction** —
        // `add_text_layer` clears the slice — so it answers without a reading,
        // which is the whole reason the readback above could be skipped. An
        // empty `before` would answer the same way through `all`, and saying so
        // in the type rather than leaning on that is what stops "nothing was
        // read" from being mistaken for "nothing was there".
        let landed_on_nothing = match &before {
            Some(bytes) => bytes.as_chunks::<4>().0.iter().all(|px| px[3] == 0),
            None => true,
        };
        // **Taken before the filter, because `record.is_none()` is two different
        // things.** It is true when a *placement* was refused the record, and
        // equally true for every ordinary paste and every lift, which carry no
        // `set_from` at all. Reading the notice off it put "The text was placed
        // as paint" on the screen after every transform commit in the
        // application — a lift's `before` spans the pixels it took, so
        // `landed_on_nothing` is false for essentially all of them.
        let was_text = set_from.is_some();
        // **A cropped placement records nothing either.** A block larger than
        // the canvas is centred and cropped by `Clip::place`, so the source
        // rectangle would record the cropped size while the next Update measures
        // the whole block again at identity — and the caption would jump the
        // first time somebody fixed a typo in it. `float_a_clip` has already put
        // the crop notice on screen, so this is silent.
        let source = float.xf.source();
        let whole = set_from.as_ref().is_some_and(|set| {
            (source.max.x - source.min.x) as u32 >= set.size.x
                && (source.max.y - source.min.y) as u32 >= set.size.y
        });
        let record = set_from.filter(|_| landed_on_nothing && whole).map(|set| {
            Box::new(umber_core::textobj::TextObject::new(
                set.block.clone(),
                set.face.clone(),
                set.colour,
                umber_core::textobj::Placement::of(&float.xf),
            ))
        });
        // Only the paint case, because the crop already has a notice of its own
        // and two dialogs for one click is worse than either.
        //
        // **The cropped case says nothing about editability, and that is now
        // worth naming rather than leaving to the crop notice.** A placement
        // onto its own layer that was cropped produces a layer named after the
        // artist's words that is *not* text — the only sign being an Update
        // button that is not offered — and the crop notice talks about the
        // canvas rather than about that. It is not raised here because two
        // dialogs for one click is still worse; what closes it properly is the
        // crop sentence saying both, which is `float_a_clip`'s to say and needs
        // to know a placement is what it is carrying. Left as a gap on purpose,
        // and it is a gap: `docs/text-tool.md` is where the repair belongs.
        let placed_over_paint = was_text && record.is_none() && whole;
        // A lift off a text layer moves the pixels and leaves the record naming
        // where they used to be, so the record goes with them. It is dropped
        // rather than composed: a placement is a rotation and a scale about one
        // source rectangle, and a second such map applied to it is a shear in
        // general, which no `Placement` can hold. Dropped **into the undo
        // entry**, so Ctrl+Z brings it back with the pixels.
        let lifted_text = float
            .lifted
            .then(|| {
                self.editor
                    .layers
                    .layers()
                    .iter()
                    .position(|l| l.slot() == Some(float.slot))
            })
            .flatten()
            .and_then(|at| self.editor.layers.take_text(at));
        let took_a_record = lifted_text.is_some();
        // **Nothing else may have recorded since the add**, or this entry sits
        // above a shape that names the layer it takes out and that shape is then
        // one `LayerStack::restore_shape` refuses. Every structural edit settles
        // the float before it records, the two reorder routes included — see
        // `Self::record_move`. Recorded before the pixels are written for no
        // reason but reading order; there is no early return left between here
        // and the end of the function.
        if let Some(made) = made {
            self.editor.commit_made_layer(made);
        }
        // **No patch at all is recorded for a placement onto its own layer**,
        // and that is the whole of its undo rather than a gap in it: the entry
        // recorded just above holds the stack as it stood before the layer
        // appeared, and taking that layer back out takes the pixels this commit
        // is about to write with it, because a `ShapeEntry::Gone` carries the
        // whole `Layer` and its `SlotClaim`. So one Ctrl+Z takes back the layer,
        // the words and the record together. `Editor::commit_made_layer` is
        // where the kind is argued.
        //
        // A lift can never be in this case: `made` is set by `place_text` alone
        // and a placement is a paste, so `lifted` is false. Stated rather than
        // asserted, because `take_text` has already run by here and a record
        // dropped on this path would be one the artist could not get back — the
        // `is_none` below is what keeps that structural instead of hopeful.
        if let Some(before) = before {
            debug_assert!(
                !own_layer,
                "a float that made its own layer also captured a patch"
            );
            let patch = PixelPatch::new(damage, float.slot, before);
            // The record and the pixels go into **one** entry, so an undo cannot
            // take the text off the canvas and leave the layer claiming it, or
            // put a lifted caption back without the record that describes it —
            // see `EditBody::Text`. `was` is what the layer held: nothing for a
            // placement, and the record a lift has just taken off.
            let carries_text = record.is_some() || took_a_record;
            self.editor.history.record(Edit::new(
                EditKind::Transform,
                if carries_text {
                    EditBody::Text {
                        patch,
                        was: lifted_text,
                    }
                } else {
                    EditBody::Pixels(patch)
                },
            ));
        } else if took_a_record {
            // Unreachable by the paragraph above, and it is put back rather than
            // dropped: a record thrown away here is a caption the artist cannot
            // get back by any route, where putting it back is merely a layer
            // that stayed text.
            log::error!("a float made its own layer and also lifted a record");
            if let Some(at) = self
                .editor
                .layers
                .layers()
                .iter()
                .position(|l| l.slot() == Some(float.slot))
                && let Some(was) = lifted_text
            {
                self.editor.layers.set_text(at, *was);
            }
        }
        if let Some(record) = record {
            // By the float's own **slot**, not by the selected row: the slot was
            // snapshotted when the float began, exactly so that selecting
            // another layer mid-gesture cannot land the commit somewhere else,
            // and the record has to follow the pixels.
            if let Some(at) = self
                .editor
                .layers
                .layers()
                .iter()
                .position(|l| l.slot() == Some(float.slot))
            {
                self.editor.layers.set_text(at, *record);
            }
        }

        let mut enc = gfx
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("finish-transform"),
            });
        canvas.commit_float(&gfx.gpu.queue, &mut enc, damage, &params);
        gfx.gpu.queue.submit(Some(enc.finish()));
        canvas.end_float(&gfx.gpu.queue);

        // The marquee follows the picture it described. Only for a lift: a
        // paste did not come out of the selection, so moving it would be a
        // claim about the artist's intent that nothing supports.
        if float.lifted {
            self.editor.carry_selection(&float.xf);
        }
        if took_a_record {
            // Named rather than discovered, and undoable: the record went into
            // the entry above, so Ctrl+Z brings the caption back editable.
            self.editor.notice = Some(Notice {
                title: "That text is paint now".to_string(),
                lines: vec![
                    "Moving text with the transform tool leaves Umber unable to say \
                     where it goes, so the layer is ordinary paint from here. Every \
                     pixel is there, and undo puts it back as text."
                        .to_string(),
                ],
            });
        }
        if placed_over_paint {
            // Named rather than discovered. The text is down and every pixel of
            // it is there; what is lost is that it can be set again, and the
            // only way somebody would otherwise find out is by looking for an
            // Update button that is not offered.
            self.editor.notice = Some(Notice {
                title: "The text was placed as paint".to_string(),
                lines: vec![
                    // **The remedy names the switch, because the switch is now
                    // what got them here.** It used to say "add a layer and
                    // place it there", which was the only route when every
                    // placement went onto the selected layer; with "On its own
                    // layer" on by default, the only way to reach this sentence
                    // is to have turned that off, so sending somebody to add a
                    // layer by hand would be advice about the long way round.
                    "It landed on a layer that already had something on it, so Umber \
                     cannot tell the text from the picture underneath and will not offer \
                     to set it again. Undo, switch on \"On its own layer\" under the \
                     Text panel, and place it again to keep it editable."
                        .to_string(),
                ],
            });
        }
        self.editor.mark_modified();
    }

    /// The pointer moved with a transform handle held, in physical pixels.
    ///
    /// The half of the click-or-rotation question that watches the travel. A
    /// press outside the box turns nothing at all until it has moved past
    /// [`PUT_DOWN_SLOP`]; once it has, the drag is applied from the point it was
    /// grabbed at — `Transform::drag` is absolute against that point, so no part
    /// of the rotation is lost by having waited.
    fn transform_moved(&mut self, screen: Vec2, uniform: bool) -> bool {
        if let Some(from) = self.put_down_at {
            if from.distance(screen) <= PUT_DOWN_SLOP {
                return false;
            }
            self.put_down_at = None;
        }
        let doc = self.editor.screen_to_doc(screen);
        self.editor.transform_moved(doc, uniform)
    }

    /// A transform handle let go of.
    ///
    /// The float itself stays up — the box is still there to be dragged again —
    /// unless the gesture turned out to be a click outside it, which is the one
    /// reading that puts the pixels down.
    fn transform_release(&mut self) {
        let put_down = self.put_down_at.take().is_some();
        self.editor.transform_release();
        if put_down {
            self.finish_transform();
        }
    }

    /// Abandon a floating transform. The layer was never written to, so this is
    /// only giving the storage back — and, for a text placement that made a
    /// layer to land on, giving that back too.
    ///
    /// **Escape is free, and a text placement is no exception to that** — which
    /// is worth stating because for a day it was one. A lift, a paste and a
    /// placement all record nothing until the commit, so abandoning any of them
    /// puts the document exactly where it was found: no entry to take off, and
    /// no redo stack drained by a `History::record` that
    /// [`Editor::unmake_layer`] could never undo. The placement's entry did
    /// briefly live at the *add*, for a reason and at that price — undo a
    /// stroke, place a caption, press Escape, and the stroke could no longer be
    /// redone. What bought it back was stopping a reorder from landing inside
    /// the gesture, which is `App::record_move`'s settling and the Layers
    /// panel's drag going through [`UiActions::reorder_layer`]. The whole
    /// argument is at [`crate::editor::MadeLayer::before`].
    ///
    /// The layer itself is empty until the commit writes into it, which is why
    /// [`Editor::unmake_layer`] drops its slice rather than parking it.
    fn cancel_transform(&mut self) -> bool {
        self.put_down_at = None;
        let Some(float) = self.editor.float.take() else {
            return false;
        };
        self.editor.unmake_layer(float.made);
        let id = self.editor.session.active_id();
        if let Some(gfx) = self.gfx.as_mut()
            && let Some(canvas) = gfx.canvases.get_mut(&id)
        {
            canvas.end_float(&gfx.gpu.queue);
        }
        self.request_redraw();
        true
    }

    /// Settle the document and answer what a copy or a cut should act on: the
    /// rectangle to read, and the mask that clips it.
    ///
    /// **A float in hand is put down first, and that is one rule for all three
    /// of copy, cut and paste.** The clipboard is a picture of the document, and
    /// while pixels are in the air the document has no definite state to take a
    /// picture of — the same reason every path that leaves it (a tab switch, a
    /// save, an export, a resize, a close) commits first. Once committed those
    /// pixels *are* the document, so what follows needs no special case.
    ///
    /// **And it deliberately gets none.** A float that arrived by *paste* did
    /// not come out of the selection, so after the commit the marquee names
    /// somewhere else and a copy answers "nothing to copy". Reading the float's
    /// destination rectangle instead is the obvious repair and is wrong, in a
    /// way that only shows up on the cut: `Transform::dest_rect` is the bounding
    /// box of the **quad**, plus a skirt, and a rectangle is not the shape of
    /// the picture. Cutting it with no mask clears every pixel in that box — the
    /// four corners left over by a rotation, whatever showed through the clip's
    /// own transparency, and the skirt — none of which the paste ever covered.
    /// That is silent damage to the layer, recorded as one entry, and worse than
    /// a Ctrl+C that does nothing. The clipboard already holds what was pasted,
    /// which is what makes the missing case cheap; putting it back needs the
    /// clip's own alpha as a mask, not its bounding box.
    fn take_region(&mut self) -> (PixelRect, Option<Arc<umber_core::Selection>>) {
        self.finish_transform();
        self.finish_stroke();
        // A *lift* carried the marquee with it at commit, so after that the
        // selection is already over the pixels that were being held.
        (
            self.editor.transform_region(),
            self.editor.selection.clone(),
        )
    }

    /// Take the selection — or the whole layer where there is none — onto
    /// Umber's clipboard, and offer it to the rest of the machine.
    ///
    /// `read_layer_rect` blocks, which is acceptable here for the same reason
    /// it is acceptable in a save: this is an explicit action and is nowhere
    /// near the drawing loop. So does the write to the desktop's clipboard,
    /// which encodes a PNG, and it is not threaded — see `sysclip`'s module
    /// docs, where the ordering against the next paste is the deciding
    /// argument.
    ///
    /// **Both clipboards are written, and Umber's own is the one that must not
    /// fail.** The desktop's is best effort — a machine with no clipboard, or
    /// an allocation it refuses — but what became of it is *remembered* rather
    /// than only logged, because a refusal leaves the desktop holding an older
    /// picture and `sysclip::decide` would otherwise believe that one over the
    /// region just copied. Copy and paste inside Umber are unaffected either
    /// way, which is what makes the failure survivable rather than invisible.
    ///
    /// What is remembered is a *picture*, not a flag, and on a platform whose
    /// clipboard does not hand back the bytes it was given it is read straight
    /// back to get one. That second read is the echo; `sysclip` has the whole
    /// argument, including which platforms pay for it and why the answer is a
    /// `const` rather than a `cfg`.
    fn copy_selection(&mut self) {
        // `take_region` puts any float down and answers for whichever state the
        // copy was asked in — that is what lets a copy mid-transform read the
        // float's own region rather than the selection it came from.
        let (rect, mask) = self.take_region();
        // Nothing to copy out of a folder: it holds no pixels of its own.
        let Some(slot) = self.editor.layers.active_slot() else {
            return;
        };
        let id = self.editor.session.active_id();

        let Some(gfx) = self.gfx.as_ref() else { return };
        let Some(canvas) = gfx.canvases.get(&id) else {
            return;
        };
        let bytes = canvas.read_layer_rect(&gfx.gpu.device, &gfx.gpu.queue, slot, rect);
        match umber_core::Clip::from_layer(rect, &bytes, mask.as_deref()) {
            Some(clip) => {
                log::info!("copied {} × {}", clip.size().x, clip.size().y);
                self.sysclip.put_image(&clip);
                self.editor.clipboard = Some(clip);
            }
            // Nothing under the selection. The previous clipboard is left
            // alone: wiping it because a copy landed on an empty patch of
            // canvas would lose whatever the artist actually meant to keep.
            None => log::info!("nothing to copy"),
        }
    }

    /// The same take, and then the pixels leave the layer.
    ///
    /// One readback serves three purposes — what goes on the clipboard, what is
    /// written back, and the undo patch — because the bytes read here *are* the
    /// pre-cut state of the rectangle. There is no second blocking read, and
    /// `Clip::cut_from_layer` is what guarantees the removal is the exact
    /// complement of what was taken rather than a second reading of the mask.
    ///
    /// **The entry is an `Erase`, and that is not a placeholder.** A cut
    /// removes coverage and undoes by putting a rectangle of pixels back, which
    /// is what an eraser stroke is and undoes as; `EditKind` carries a variant
    /// only where the engine can restore something, and two rows that undo
    /// identically must not have two names — the same rule that keeps a paste
    /// filed under Transform.
    ///
    /// **The patch is the rectangle, not the cells a mark reached**, because a
    /// cut has no `TileMask` to have accumulated one from. With nothing selected
    /// that rectangle is the whole canvas, so on the 10000² document the Undo
    /// section uses as its bound a bare Ctrl+X costs 400 MB and the 512 MB
    /// budget holds exactly one — the history before it ages out. That follows
    /// from the same rule a stroke across such a canvas follows and is said here
    /// rather than left to look like a fault.
    fn cut_selection(&mut self) {
        // **The one gate cutting has.** An explicit command with one obvious
        // outcome, so a lock says so, exactly as a paste onto a locked layer
        // does — and text says so too, because a cut takes coverage off the
        // layer's own pixels and would leave the record describing letters
        // that are no longer there. The fingerprint does not cover it: a save
        // fingerprints the pixels it is writing, so the file would agree with
        // itself and the next open would re-render the whole caption back.
        //
        // Exhaustive with no catch-all, so a fifth refusal cannot arrive
        // without somebody deciding whether a cut is allowed through it.
        if let Some(why) = self
            .editor
            .layers
            .active_refusal(umber_core::EditTarget::Layer)
        {
            // Silent for a folder and a missing layer, which the `active_slot`
            // read below would return for anyway.
            if let Some(notice) = cut_refusal(why) {
                self.editor.notice = Some(notice);
            }
            return;
        }
        let (rect, mask) = self.take_region();
        // Nothing to cut out of a folder: it holds no pixels of its own, so
        // there is nothing to take and nothing to write back. Silent rather
        // than a notice, for the reason the copy above is — a folder is a
        // perfectly ordinary thing to have selected.
        let Some(slot) = self.editor.layers.active_slot() else {
            return;
        };
        let id = self.editor.session.active_id();

        // Mutable because writing a slice bumps its thumbnail revision — the
        // list has to redraw the row a cut just emptied.
        let Some(gfx) = self.gfx.as_mut() else { return };
        let Some(canvas) = gfx.canvases.get_mut(&id) else {
            return;
        };
        let bytes = canvas.read_layer_rect(&gfx.gpu.device, &gfx.gpu.queue, slot, rect);
        // `None` on exactly the terms a copy gets it: there was nothing under
        // the selection. The layer is then left alone rather than written with
        // a copy of itself and given a history entry that restores nothing.
        let Some(cut) = umber_core::Clip::cut_from_layer(rect, &bytes, mask.as_deref()) else {
            log::info!("nothing to cut");
            return;
        };
        canvas.write_layer_rect(&gfx.gpu.device, &gfx.gpu.queue, slot, rect, &cut.remainder);
        log::info!("cut {} × {}", cut.clip.size().x, cut.clip.size().y);

        self.editor.history.record(Edit::new(
            EditKind::Erase,
            PixelPatch::new(rect, slot, bytes),
        ));
        // The desktop gets exactly what the copy would have given it: a cut is
        // a copy plus the removal, and `Clip::cut_from_layer` is what makes the
        // two halves the same take.
        self.sysclip.put_image(&cut.clip);
        self.editor.clipboard = Some(cut.clip);
        self.editor.mark_modified();
        self.request_redraw();
    }

    /// Put the clipboard down as a floating transform, ready to be moved.
    ///
    /// It arrives floating rather than committed, which is the whole reason the
    /// two features are one: a paste that had already been baked into the layer
    /// would have to be undone to be repositioned. That is as true of a
    /// screenshot off the desktop as it is of Umber's own copy — it arrives
    /// where it can be dragged, turned and scaled before it is anywhere.
    ///
    /// **Which of the two clipboards it comes off is `sysclip::decide`'s**, a
    /// pure function of what each is holding, so the rule is testable without a
    /// display server — which is the only way it is tested at all, because no
    /// test here may touch the real clipboard. Where a picture *goes* is
    /// `Clip::place`'s, in `umber-core`, and a foreign picture is an ordinary
    /// clip: there is deliberately no second placer for one.
    ///
    /// **A picture off the desktop is adopted only once it has actually been
    /// put down.** Adopting it up front is the obvious place and is wrong: a
    /// Ctrl+V on a locked layer or with a folder selected is refused by
    /// `begin_float`, and having already overwritten `Editor::clipboard` it
    /// would have thrown away the region the artist copied in Umber — to paste
    /// nothing. The desktop is unaffected by the refusal, so the next Ctrl+V
    /// finds the same picture again.
    ///
    /// The read blocks, which is what an explicit Ctrl+V may do and the drawing
    /// loop may not. It is not threaded, and the reason is in `sysclip`.
    fn paste(&mut self) {
        // The desktop is asked *first*, so a picture copied in another
        // application half a second ago is the one that lands. `on_desktop` is
        // what the desktop should be handing back for Umber's own clip, without
        // which a copy the desktop refused would be overruled by whatever it
        // held before, and a platform that does not return what it was given
        // would never have its own copy recognised — see `sysclip`.
        let taken = self.sysclip.take_image();
        let (clip, foreign) = match sysclip::decide(
            taken,
            self.editor.clipboard.as_ref(),
            self.sysclip.on_desktop(),
        ) {
            Paste::Nothing => return,
            Paste::Mine(clip) => (clip, false),
            Paste::Theirs(clip) => {
                log::info!(
                    "pasting {} × {} off the desktop's clipboard",
                    clip.size().x,
                    clip.size().y
                );
                (clip, true)
            }
        };
        if !self.float_a_clip(&clip, "pasted") {
            // Refused — off the canvas, or a locked layer, or a folder, which
            // `float_a_clip` has already said so about. Nothing has been
            // pasted, so nothing is adopted: Umber's own clipboard has to
            // survive a paste that did not happen, or Ctrl+V on the wrong layer
            // would throw away the region the artist copied. The desktop still
            // holds its picture, so the next Ctrl+V finds it again.
            return;
        }
        // Adopted only now, and only for a picture that came off the desktop:
        // a second Ctrl+V then puts down the same picture once the desktop's
        // clipboard has moved on, which is the rule that keeps Umber's own copy
        // alive when somebody copies a line of text. `note_adopted` is what
        // stops `decide` reading the adopted clip as one the desktop never
        // received.
        if foreign {
            self.editor.clipboard = Some(clip);
            self.sysclip.note_adopted();
        }
    }

    /// Put a rectangle of pixels on the canvas as a floating transform.
    ///
    /// The whole of what a paste does after it has decided *what* to put down,
    /// and therefore the whole of what placing a block of text does: `verb`
    /// is the only difference between the two, and it is a word in a sentence.
    /// Sharing it is what stops the crop notice, the centring rule and the
    /// switch to the transform tool being stated twice and drifting.
    ///
    /// False when nothing was put down — off the canvas entirely, a locked
    /// layer, or a folder selected. The last two have already raised a notice
    /// of their own inside `begin_float`.
    fn float_a_clip(&mut self, clip: &Clip, verb: &str) -> bool {
        self.finish_transform();
        self.finish_stroke();
        // The paste ends in the transform tool, and the `set_tool` below is
        // where the Path tool would otherwise be settled, with the float
        // already up: a draft landing under a standing float. So the draft is
        // settled here, first, and a layer it made is wiped before the float
        // reads the stack.
        if self.editor.ui.tool == Tool::Path {
            self.editor.settle_path_tool_noting();
            self.drain_path_layers();
        } else {
            // The Select and the Transform tools keep the Path tool's pick,
            // and a box round its points under a float would be two things
            // answering one press.
            self.editor.path_tool.let_go();
        }

        let doc = self.editor.doc.size;
        // Into the middle of the selection where there is one — "put it into
        // what I marked out" — and otherwise into the middle of what the artist
        // is looking at. Something that lands in a corner of the canvas nobody
        // is looking at appears to have done nothing.
        let centre = match self.editor.selection.as_ref() {
            Some(sel) => {
                let b = sel.bounds();
                Vec2::new(
                    b.x as f32 + b.width as f32 * 0.5,
                    b.y as f32 + b.height as f32 * 0.5,
                )
            }
            None => self
                .editor
                .camera
                .center
                .clamp(Vec2::ZERO, self.editor.doc.size_vec2()),
        };
        let Some(placed) = clip.place(doc, centre) else {
            log::info!("what was {verb} landed entirely off the canvas");
            return false;
        };
        if placed.rect.width < clip.size().x || placed.rect.height < clip.size().y {
            // Said out loud rather than logged, for the same reason an import
            // that loses something says so: silently cropping somebody's
            // picture is worse than refusing to.
            self.editor.notice = Some(Notice {
                title: format!("What was {verb} was cropped"),
                lines: vec![format!(
                    "It is {} × {} and this canvas is {} × {}, so only the middle of it \
                     reached the canvas. Enlarge the canvas under File → Canvas settings \
                     and try again to keep the rest.",
                    clip.size().x,
                    clip.size().y,
                    doc.x,
                    doc.y,
                )],
            });
        }
        if !self.begin_float(placed.rect, Some(&placed.pixels)) {
            return false;
        }
        // The box has handles, and they are the transform tool's. Landing in
        // another tool would leave a preview nothing could act on.
        self.editor.set_tool(Tool::Transform);
        self.request_redraw();
        true
    }

    /// Set the Text module's block and float it over the canvas.
    ///
    /// **Placed text is a paste**, and this is that sentence written out: the
    /// coverage becomes a `Clip` in the artist's own colour and goes through
    /// the same [`Self::float_a_clip`] Ctrl+V does. So it arrives with the
    /// transform tool's handles, Escape abandons it, a click outside puts it
    /// down, the undo entry is the `Transform` a paste already records, and the
    /// preview is byte for byte what commits — none of which is restated
    /// anywhere, and none of which reaches `umber-render`, `composite.wgsl` or
    /// the file format.
    ///
    /// Blocking: a font file is read and the glyphs are rasterised. That is
    /// what an explicit click may do and the drawing loop may not, exactly as
    /// the export and the blocking readback are.
    fn place_text(&mut self) {
        let (setting, face) = match self.editor.text.set_and_record() {
            Ok(both) => both,
            Err(err) => {
                // Every one of these is a finished sentence rather than a code:
                // the panel is where the artist was looking, and being told
                // "nothing happened" is the failure a notice exists to prevent.
                //
                // The sentences themselves are `textpanel::refusal`'s and there
                // is one copy of them, because the panel now says the same
                // things: it draws the refusal under the preview and disables
                // Place with it as the tooltip, since `build_preview` has
                // already set the real block and knows the exact error. This
                // notice stays as the belt to that gate's braces — the gate
                // catches the click, the notice catches a route that goes round
                // the gate, exactly as the lock is refused in both places.
                self.editor.notice = Some(Notice {
                    title: "Nothing was placed".to_string(),
                    lines: vec![crate::textpanel::refusal(err)],
                });
                return;
            }
        };
        let colour = self.editor.text_colour();
        let Some(clip) = setting.clip(colour) else {
            return;
        };
        let block = self.editor.text.block.clone();

        // **Before the layer is made, not by `float_a_clip` afterwards.** That
        // function opens by settling whatever is already in flight, and a
        // previous float committing *after* this add would record its entry
        // after the add it knows nothing about. Settling here makes the order
        // what it reads as. Both are no-ops by the time `float_a_clip` repeats
        // them, which is why it may go on doing so.
        self.finish_transform();
        self.finish_stroke();

        let made = if self.editor.ui.text_own_layer {
            match self.add_text_layer(&block.text) {
                Ok(made) => Some(made),
                Err(notice) => {
                    self.editor.notice = Some(notice);
                    return;
                }
            }
        } else {
            None
        };

        if self.float_a_clip(&clip, "set") {
            // **After** the float, never before: `begin_float` clears this as
            // it installs one, so setting it first would be thrown away, and a
            // placement that was refused must not leave a record waiting for
            // the next paste to commit. See `Editor::float_text`.
            self.editor.float_text = Some(Box::new(crate::editor::PlacedText {
                block,
                face,
                colour,
                size: clip.size(),
            }));
            match self.editor.float.as_mut() {
                // The claim on the layer travels with the float rather than
                // beside it, so every path that abandons one gives the layer
                // back. See `Floating::made`.
                Some(float) => float.made = made,
                // Unreachable: `float_a_clip` answering true means `begin_float`
                // installed one. Written as the other arm rather than as a
                // silent `if let` so that "no path leaves the layer behind" is
                // structural — a `None` that quietly dropped `made` would leave
                // a layer whose claim nothing holds, which is the one thing this
                // field exists to make impossible.
                None => self.editor.unmake_layer(made),
            }
        } else if let Some(made) = made {
            // The float was refused after the layer was made — no spare slice
            // to preview into, or a clip that landed entirely off the canvas.
            // Nothing was recorded, so the layer has to go back rather than be
            // left in the stack with no entry that could take it out.
            self.editor.unmake_layer(Some(made));
        }
    }

    /// Add the layer a text placement puts its words on, and carry the shape
    /// its one undo entry will be made of.
    ///
    /// [`Self::add_layer`], with the name taken from the text and with what it
    /// hands back. **One entry is the placement's whole undo**, and that is the
    /// design rather than a coincidence: the layer is new, so taking it back out
    /// takes its pixels with it — a `ShapeEntry::Gone` carries the whole `Layer`
    /// with its `SlotClaim` — so `finish_transform` captures no patch for this
    /// case and does not block on a readback. One Ctrl+Z takes back the layer,
    /// the words on it and its record together, which is one entry for one thing
    /// the artist did.
    ///
    /// **Nothing is recorded here.** The shape the entry will be made of is
    /// snapshotted onto the [`crate::editor::MadeLayer`] and recorded at the
    /// commit, by `Editor::commit_made_layer`; that field's docs have the
    /// argument, including why the entry spent a day at this end instead.
    ///
    /// It therefore does **not** `mark_modified` either. The window between
    /// Place and the commit ends either in a commit, which marks it, or in a
    /// cancel, which leaves the document exactly as it was found — and a dot
    /// claiming unsaved work after an Escape that changed nothing is a claim
    /// about the document that is not true.
    ///
    /// `Err` carries the sentence to show. Both refusals are ones the Place
    /// button is already disabled for, so this catches a route that goes round
    /// the button — the arrangement the lock keeps in `begin_float`.
    fn add_text_layer(&mut self, text: &str) -> Result<crate::editor::MadeLayer, Notice> {
        // **The stack's own limits before the device's**, `add_layer`'s order
        // and for `add_layer`'s reason: reserving ahead of a refusal the model
        // is about to make grows the texture array for a layer that will not
        // exist, and answers a full stack with a sentence about graphics memory.
        //
        // A sentence per reason, which is the whole point of `add_refusal`
        // answering an enum: "there is no room" told to somebody whose folder is
        // merely nested too deep sends them to delete a layer that would not
        // have helped.
        match self.editor.layers.add_refusal() {
            Some(umber_core::AddRefusal::StackFull) => {
                return Err(Notice {
                    title: "There is no room for another layer".to_string(),
                    lines: vec![
                        concat!(
                            crate::editor::stack_full_line!(),
                            " Delete a layer to make room, or switch off \"On its own layer\" \
                         under the Text panel to set the words on the layer that is \
                         selected."
                        )
                        .to_string(),
                    ],
                });
            }
            Some(umber_core::AddRefusal::TooDeep) => {
                return Err(Notice {
                    title: "That folder is nested as deep as it goes".to_string(),
                    lines: vec![
                        "A layer inside it would be one level too deep. Select a layer \
                         outside it, or switch off \"On its own layer\" under the Text \
                         panel."
                            .to_string(),
                    ],
                });
            }
            None => {}
        }
        if let Err(refused) = self.reserve_a_slice() {
            return Err(vram::slice_refused("a layer", &refused));
        }
        // **The model half is `Editor`'s, and so is the recording that follows
        // it a gesture later.** Split there rather than written here so both can
        // be driven with no window: a critic deleted the recording when it lived
        // at this call site and all 856 tests stayed green, which is "a guard on
        // a model is not a guard on the call site" with a crate boundary in the
        // way. Nothing is recorded at this point; `Editor::commit_made_layer` is
        // what does it, from `finish_transform`.
        let made = match self.editor.make_text_layer(text) {
            Some(made) => made,
            // A parked layer may be holding the last slice; give the oldest
            // entries up and try once more. Only the pool can be the reason by
            // this point, because the other two refusals were answered above -
            // `add_layer` states the same argument at length.
            None if self.free_a_slot() => match self.editor.make_text_layer(text) {
                Some(made) => made,
                None => return Err(no_slice_left()),
            },
            None => return Err(no_slice_left()),
        };
        let slot = self
            .editor
            .layers
            .get(self.editor.layers.active_index())
            .and_then(umber_core::Layer::slot);
        let needed = self.editor.layers.slot_capacity_needed();
        let id = self.editor.session.active_id();
        if let Some(gfx) = self.gfx.as_mut()
            && let Some(canvas) = gfx.canvases.get_mut(&id)
        {
            canvas.ensure_slots(&gfx.gpu.device, &gfx.gpu.queue, needed);
            // A recycled slot still holds the last layer's pixels, and here that
            // matters twice over: the commit decides whether to keep the record
            // by reading what the destination held, so a slice left dirty would
            // make a placement onto a brand new layer report itself as paint.
            if let Some(slot) = slot {
                canvas.clear_layer(&gfx.gpu.queue, slot);
            }
        }
        Ok(made)
    }

    /// Set the selected text layer again from what the Text panel is showing.
    ///
    /// **In place, and deliberately not as a float.** The record already says
    /// where the text goes, so there is nothing for a box to decide; putting one
    /// up would make "a float exists only with the transform tool in hand" —
    /// checked in three places — learn a second tool, which is the sixth call
    /// site `docs/text-tool.md` §4 is worried about. Moving and turning stays
    /// the transform tool's job.
    ///
    /// The whole of it is: rasterise the new text through the placement's own
    /// matrix, read back the rectangle it is about to occupy together with the
    /// one the old text occupied, write that union with the old text gone and
    /// the new one in it, and record both the pixels and the record in one undo
    /// entry.
    ///
    /// Blocking, on a font file, on the rasteriser and on a GPU readback. That
    /// is what an explicit click may do; nothing here is reachable from the
    /// drawing loop, which is exactly why this is a button and not a re-render
    /// per keystroke.
    fn update_text_layer(&mut self) {
        use umber_core::text;
        use umber_core::textobj::{Placement, TextObject};

        let Some(editing) = self.editor.text.editing.as_ref() else {
            return;
        };
        // **The document, not only the slot.** A slot is a slice of one
        // document's texture array, so slot 3 is a different layer in every tab
        // — the reason `Editing` and `Thumbs`' cache are both keyed by document.
        // `sync_editing` ran earlier in this frame and would have dropped a
        // stale target, so this cannot fire; a write into another document's
        // canvas is not a thing to leave resting on the order two functions
        // happen to be called in.
        if editing.doc != self.editor.session.active_id() {
            return;
        }
        // **The one gate this operation has, and it is a sixth operation that
        // writes pixels.** `refusal_at` cannot supply it on its own: it answers
        // `Locked` before `Text`, and this whole path exists for a layer that
        // answers `Text`. So the lock is read directly, exactly as
        // `clear_active_layer` reads it, and the button is disabled to match —
        // this catches a route that goes round the button.
        if self.editor.layers.active_is_locked() {
            return;
        }
        let (slot, colour) = (editing.slot, editing.colour);
        let was = editing.original.clone();
        // By slot, never by the selected row: the panel is keyed by slot for
        // the reason a `PixelPatch` names one, and a reorder between the click
        // and this must not write the caption onto another layer.
        let Some(at) = self
            .editor
            .layers
            .layers()
            .iter()
            .position(|l| l.slot() == Some(slot))
        else {
            return;
        };

        // **The exact face, never `FontLibrary::resolve`'s substitute.** The
        // panel's own pickers may name something else by now — a family the
        // artist scrolled to — and what decides the letterforms is what the
        // *panel* is showing, so this resolves the pair in the boxes and
        // refuses when that pair is not here. Re-rendering in a substituted
        // face changes the picture silently, which is what `TextFace::resolve`
        // exists to refuse.
        let wanted = umber_core::textobj::TextFace {
            family: self.editor.text.family.clone(),
            style: self.editor.text.style.clone(),
            postscript: String::new(),
        };
        let Some(face) = wanted.resolve(self.editor.text.fonts.library()).cloned() else {
            self.editor.notice = Some(Notice {
                title: "That font is not on this machine".to_string(),
                lines: vec![wanted.missing_notice()],
            });
            return;
        };
        let Some(data) = face.load() else {
            self.editor.notice = Some(Notice {
                title: "Nothing was set".to_string(),
                lines: vec![crate::textpanel::refusal(
                    umber_core::text::TextError::Unreadable,
                )],
            });
            return;
        };
        let record_face = umber_core::textobj::TextFace::of(
            &face,
            data.font()
                .as_ref()
                .map(umber_core::textobj::postscript_name)
                .unwrap_or_default(),
        );

        let block = self.editor.text.block.clone();
        let doc = self.editor.doc.size;
        // Two rasterisations, and the first one earns its keep. `set_through`
        // measures the ink through the map, so where the buffer's top-left
        // lands depends on the block — a longer caption has a different ink
        // origin in the block's own space. Setting once at identity says both
        // where that origin is *and* how large the block is in identity space,
        // which is what the source rectangle has to become.
        let identity = match text::set_through(&face, &data, &block, umber_core::Affine::IDENTITY) {
            Ok(placed) => placed,
            Err(err) => {
                self.editor.notice = Some(Notice {
                    title: "Nothing was set".to_string(),
                    lines: vec![crate::textpanel::refusal(err)],
                });
                return;
            }
        };

        // The source rectangle grows with the text, and `Transform::reseat` is
        // what lets it: the centre of the source is the pivot for the scale and
        // the rotation, so `Transform::identity(new_rect)` would throw away
        // every drag the artist made. Reseating leaves `apply` identical for
        // every point, so nothing already on the canvas moves by a millionth of
        // a pixel.
        let mut xf = was.placement.transform();
        // **Where the old text is, taken before the reseat and not after.**
        // `reseat` leaves the *map* identical for every point and deliberately
        // changes the source rectangle, so `dest_rect` afterwards is the bounding
        // box of the **new** block — which for a caption somebody shortened is
        // smaller than the one on the canvas, and every letter outside it would
        // be left standing. This is the rectangle to clear, so it has to be the
        // one the old text occupies.
        let old_rect = xf.dest_rect(doc);
        let source = umber_core::PixelRect {
            x: was.placement.source.x,
            y: was.placement.source.y,
            width: identity.setting.width,
            height: identity.setting.height,
        };
        xf.reseat(source);
        let m = xf.matrix();
        // Block space to the document: the block's ink origin lands where the
        // old setting's top-left sat, and the placement's own matrix carries it
        // from there. So a caption that grows grows to the right and down from
        // where it is, and one that is turned stays turned.
        let anchor = glam::Vec2::new(source.x as f32, source.y as f32)
            - glam::Vec2::new(identity.at.x as f32, identity.at.y as f32);
        let map = umber_core::Affine {
            m: m.m,
            t: m.m * anchor + m.t,
        };
        let placed = match text::set_through(&face, &data, &block, map) {
            Ok(placed) => placed,
            Err(err) => {
                self.editor.notice = Some(Notice {
                    title: "Nothing was set".to_string(),
                    lines: vec![crate::textpanel::refusal(err)],
                });
                return;
            }
        };
        let Some((new_rect, pixels)) = placed.layer_rect(colour, doc) else {
            self.editor.notice = Some(Notice {
                title: "Nothing was set".to_string(),
                lines: vec![
                    "At this size the text falls entirely off the canvas. Make it \
                     smaller, or move it back with the transform tool."
                        .to_string(),
                ],
            });
            return;
        };
        // Everywhere the old text was and everywhere the new one is going. Too
        // tight on the first half leaves letters of the old caption standing;
        // too tight on the second is a mark that is never written.
        let union = match old_rect {
            Some(old) => union_rect(old, new_rect),
            None => new_rect,
        };

        let id = self.editor.session.active_id();
        let Some(gfx) = self.gfx.as_mut() else { return };
        let Some(canvas) = gfx.canvases.get_mut(&id) else {
            return;
        };
        // One blocking read, which is both the undo patch and the check below.
        let before = canvas.read_layer_rect(&gfx.gpu.device, &gfx.gpu.queue, slot, union);

        // **The half of the invariant that Place could not establish.** A
        // placement only records where it landed on nothing, and the paint gate
        // keeps that true inside the *old* rectangle from then on. What neither
        // covers is the part of the union outside it: the artist may have
        // painted there before the text was ever placed, and clearing it to
        // make room would destroy that paint with no way back.
        if !rect_is_clear_outside(union, old_rect, &before) {
            self.editor.notice = Some(Notice {
                title: "There is paint where the text would grow".to_string(),
                lines: vec![
                    "Setting it again would have to clear that paint, and Umber cannot \
                     put it back afterwards. Move the paint to another layer, or make \
                     the text smaller."
                        .to_string(),
                ],
            });
            return;
        }

        // The union with the old text gone and the new one in it, in one write.
        // Zeroes are a fully transparent premultiplied pixel, which is what
        // clearing means in this form.
        let mut buffer = vec![0u8; (union.area() * 4) as usize];
        blit_into(&mut buffer, union, &pixels, new_rect);
        canvas.write_layer_rect(&gfx.gpu.device, &gfx.gpu.queue, slot, union, &buffer);

        let now = TextObject::new(block, record_face, colour, Placement::of(&xf));
        self.editor.history.record(Edit::new(
            EditKind::Transform,
            EditBody::Text {
                patch: PixelPatch::new(union, slot, before),
                was: Some(Box::new(was)),
            },
        ));
        self.editor.layers.set_text(at, now.clone());
        // The panel is now editing *this* record: without it "nothing has
        // changed" would go on comparing against the caption before the edit,
        // so Update would stay live and a second press would record an entry
        // for replacing the text with itself.
        if let Some(editing) = self.editor.text.editing.as_mut() {
            editing.original = now;
        }
        self.editor.mark_modified();
        self.request_redraw();
    }

    /// Take the record off the selected layer, keeping every pixel.
    ///
    /// **This is the whole of "convert to paint".** It changes no pixel, so
    /// there is nothing to undo and no [`EditKind`] for it — the layer simply
    /// stops claiming the pixels can be set again, and `refusal_at` lets a
    /// brush through from the next stroke on.
    fn convert_text_to_paint(&mut self) {
        // Gated on the lock like every other edit to a layer, and the button is
        // disabled to match. It changes no pixel, but it changes what the file
        // carries and what may be painted on the layer afterwards, which is
        // exactly what a lock is a statement about.
        if self.editor.layers.active_is_locked() {
            return;
        }
        let at = self.editor.layers.active_index();
        if self.editor.layers.take_text(at).is_none() {
            return;
        }
        // The panel is pointed at a layer that is no longer text, so the next
        // frame's `sync_editing` puts the composing block back. Marked modified
        // because the *file* changes: the record is written into it.
        self.editor.mark_modified();
        self.request_redraw();
    }

    /// Move the document to `position` in the history — the number of recorded
    /// edits that should be applied — which is what clicking a row of the
    /// History module asks for.
    ///
    /// Carried out as that many single steps rather than as one jump. Each is a
    /// blocking read and write of one damaged rect, so a jump of eight costs
    /// exactly what eight presses of undo cost; a "jump" that restored a
    /// snapshot instead would need the snapshots this history exists not to
    /// keep. Acceptable on an explicit click and nowhere near the drawing loop.
    ///
    /// [`umber_core::History::steps_to`] clamps the count to what is held, so
    /// a click on a list drawn a frame ago cannot run past the end.
    /// **A step that does nothing stops the jump**, because the entry it
    /// refused is still on the stack: carrying on would try the same refused
    /// flip once per remaining step, raising a notice each time and never
    /// getting past it. Stopping leaves the cursor exactly where the refusal
    /// found it, which is the state the artist can act on.
    fn jump_history(&mut self, position: usize) {
        // A step that refuses stops the walk. Carrying on would spend the
        // remaining count on calls that each do nothing but re-raise the same
        // notice, and would leave the artist reading a box about a flip after
        // the six strokes above it had already been stepped over — which they
        // have, correctly: a partial jump is exactly what pressing Ctrl+Z by
        // hand until it stopped working would have given.
        //
        // **The panel's rows are deliberately not disabled to match, where the
        // Edit menu's are**, and the asymmetry is decided rather than
        // overlooked. A menu row stands for *one* command with one outcome, so
        // one that will raise a box instead of acting is a control that lies.
        // A History row stands for a *position*, and every row above the flip
        // is genuinely reachable; greying out the ones below it would grey out
        // most of the list on the strength of one entry in the middle, and the
        // row somebody clicks does not say which entry will stop the walk. So
        // the click is honoured as far as it goes and the notice says where it
        // stopped — which is why that notice may not claim nothing happened.
        // See `flip_step_refusal`.
        match self.editor.history.steps_to(position) {
            Jump::Stay => {}
            Jump::Undo(steps) => {
                for _ in 0..steps {
                    if !self.undo() {
                        break;
                    }
                }
            }
            Jump::Redo(steps) => {
                for _ in 0..steps {
                    if !self.redo() {
                        break;
                    }
                }
            }
        }
    }

    /// Erase the active layer, leaving the rest of the stack alone.
    fn clear_active_layer(&mut self) {
        // **The one gate a lock has on clearing.** The menu item is disabled to
        // match, so this only catches a shortcut.
        //
        // **And the vector layer's.** It has no pixels to clear, and the
        // history is thrown out below, so letting a clear through would cost
        // somebody their undo for a command that did nothing. The menu item is
        // disabled from the same reading, `editor::clear_layer_refusal`.
        if editor::clear_layer_refusal(&self.editor.layers).is_some() {
            return;
        }
        // Abandoned rather than committed: clearing the layer is the artist
        // saying they want none of it, and putting the floating pixels down
        // first only to wipe them would be theatre.
        self.cancel_transform();
        // A folder has nothing to clear. Deleting it is a different command and
        // is the one that would remove what is inside it.
        let Some(slot) = self.editor.layers.active_slot() else {
            return;
        };
        let id = self.editor.session.active_id();
        let Some(gfx) = self.gfx.as_mut() else { return };
        let Some(canvas) = gfx.canvases.get_mut(&id) else {
            return;
        };
        // **A clear takes the text record off, and `refusal_at` deliberately
        // does not refuse it.** Clearing genuinely means to replace the pixels,
        // so the record has to go with them — leave it and the next save writes
        // text over a blank layer with a fingerprint that agrees, and reopening
        // re-renders a caption somebody cleared. Nothing to undo here either
        // way: the history is thrown out below.
        //
        // After the GPU is in hand, so a document with no renderer cannot lose
        // its record while keeping its pixels.
        let at = self.editor.layers.active_index();
        self.editor.layers.take_text(at);
        let mut enc = gfx
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("clear"),
            });
        canvas.clear_layer(&gfx.gpu.queue, slot);
        canvas.clear_stroke(&gfx.gpu.device, &mut enc);
        gfx.gpu.queue.submit(Some(enc.finish()));
        // Undo entries reference pixels that no longer exist in any meaningful
        // sense; keeping them would let undo resurrect part of a cleared layer.
        self.editor.history.clear();
        self.editor.mark_modified();
    }

    /// Give the history's oldest entries up until the document has a texture
    /// slice to hand out, and say whether it now has.
    ///
    /// **The one release, in front of the three operations that take a slice**
    /// — a layer, a mask, a transform's preview — because the ceiling is now
    /// something a history competes for: a deleted layer's slice is parked in
    /// the entry that could put it back, so a session of adding and deleting
    /// can walk the pool empty where before a delete returned the number on the
    /// spot. It cannot live in `umber-render`, which is where the float's gate
    /// is and which cannot see a `History`.
    ///
    /// A `SlotRoom` rather than the stack itself, because the history is being
    /// mutated while the question is asked and the two are separate fields.
    ///
    /// **Called after the operation has been refused, never before it.**
    /// `free_until` gives nothing up while there is already room, so in the
    /// ordinary case this costs one lock and nothing else — but a layer can
    /// also be refused for reasons a released slice would not mend, a full
    /// stack most of all, and freeing first would throw an artist's oldest
    /// edits away to make room for something that was never going to happen.
    fn free_a_slot(&mut self) -> bool {
        self.editor.free_a_slot()
    }

    /// The same, for the one caller that needs a slice **above everything
    /// claimed** rather than merely a spare one.
    ///
    /// `CanvasRenderer::begin_float` takes its preview at
    /// `slot_capacity_needed`, which is what stops it rendering into a parked
    /// layer's pixels — so a pool holding a gap in the middle can satisfy
    /// `has_room` and still refuse the float. Asking the wrong question here is
    /// a valve that never opens: the history would answer "there is room" and
    /// give nothing up, and the transform tool would stay refused.
    ///
    /// **It refuses to spend the history where spending cannot help**, and that
    /// guard is not belt and braces. Unlike [`Self::free_a_slot`], which
    /// succeeds the moment it releases *any* claim, this one is satisfied only
    /// by releasing the claim at the **top** of the range — the tail is all
    /// `SlotPool::give_back` can compact. So where the live stack itself
    /// reaches the ceiling, no eviction whatever can help, and without the
    /// guard `free_until` would empty the undo stack, drain the redo stack and
    /// then answer false.
    ///
    /// **`live_slot_ceiling` is one past the highest slot *number* a live layer
    /// holds, not a count of live layers**, and reading it as a count is the
    /// mistake to avoid here. Parked slices push the numbering up and
    /// `SlotPool::give_back` compacts only the *tail*, so a layer created while
    /// most of the range is parked takes a number near the top and holds it
    /// there however much history is then given up. Two live layers are enough.
    /// This is why the guard is not made redundant by the slice ceiling being
    /// far above what a stack can claim on its own.
    ///
    /// The document this used to be described with was 64 layers each with a
    /// mask, and that was **already** wrong: 128 slices against the ceiling of
    /// 129 left `has_headroom` true, so the first `if` returned and the guard
    /// never ran. It is further from the ceiling now, at 256.
    fn free_headroom(&mut self) -> bool {
        let room = self.editor.layers.room();
        if room.has_headroom() {
            return true;
        }
        if self.editor.layers.live_slot_ceiling() >= umber_core::LayerStack::MAX_SLOTS {
            return false;
        }
        self.editor.history.free_until(move || room.has_headroom())
    }

    /// Turn the selection's outline into cut or plot paths, on the active
    /// vector layer or on a layer made for them.
    ///
    /// **A thin caller.** `Editor::plan_path_from_selection` decides everything
    /// that can be decided from the model, and `Editor::apply_path_plan` changes
    /// the stack and records the entry; what is left here is what needs a
    /// window or a device: putting the picture down first, reserving the slice a
    /// new layer takes, giving a parked one up when the pool is dry, and
    /// preparing the slice on the GPU. None of those lines is under test, which
    /// is the cost of `UmberApp` not being constructible without a window.
    ///
    /// The selection stays: the artist is likely to ask for the other kind next.
    fn path_from_selection(&mut self, role: umber_core::PathRole) {
        // The rule every path that touches the document follows. A stroke's
        // wet scratch and a float's preview slice both stand in front of a
        // layer, and a layer made now would take the next slice.
        self.finish_stroke();
        self.finish_transform();
        let plan = match self.editor.plan_path_from_selection(role) {
            Ok(Some(plan)) => plan,
            // The menu rows are disabled without a selection, so this is the
            // keystroke, which says nothing, as Copy does.
            Ok(None) => return,
            Err(notice) => {
                self.editor.notice = Some(notice);
                return;
            }
        };
        let adds_a_layer = plan.adds_a_layer();
        self.carry_out_path_plan(plan, adds_a_layer);
    }

    /// Make an empty vector layer above the active entry, for the artist to put
    /// paths on later. The Layers panel's mark and the unbound shortcut.
    ///
    /// The same route as a layer made from the selection, with an empty record,
    /// so the two cannot disagree about where it goes or what undoes it.
    fn add_vector_layer(&mut self) {
        self.finish_stroke();
        self.finish_transform();
        match self.editor.plan_new_vector_layer() {
            Ok(plan) => {
                self.carry_out_path_plan(plan, true);
            }
            Err(notice) => self.editor.notice = Some(notice),
        }
    }

    /// The half of every path command that needs a device. True when the plan
    /// was carried out; false when a refusal was raised as a notice instead.
    fn carry_out_path_plan(&mut self, plan: crate::editor::PathPlan, adds_a_layer: bool) -> bool {
        // **The device's refusal after the stack's own**, `add_layer`'s order.
        // The plan has already answered a full stack and a nested-too-deep
        // folder, so a refusal here is graphics memory and says so.
        if adds_a_layer && let Err(refused) = self.reserve_a_slice() {
            self.editor.notice = Some(vram::slice_refused("a layer", &refused));
            return false;
        }
        use crate::editor::PathApplyRefusal;
        let refused = match self.editor.apply_path_plan(plan) {
            Ok(()) => None,
            // The pool is dry: give a parked slice back and try once more, as
            // every other way of adding a layer does. Only a new layer is
            // handed back for this; an append takes no slice.
            Err(PathApplyRefusal::NoSlice(plan)) if self.free_a_slot() => {
                self.editor.apply_path_plan(plan).err()
            }
            Err(why) => Some(why),
        };
        match refused {
            None => {}
            Some(PathApplyRefusal::NoSlice(_)) => {
                self.editor.notice = Some(no_slice_left());
                return false;
            }
            Some(PathApplyRefusal::Declined(why)) => {
                self.editor.notice = Some(crate::editor::path_refusal(why));
                return false;
            }
        }
        if adds_a_layer {
            let slot = self.editor.layers.active_slot();
            let needed = self.editor.layers.slot_capacity_needed();
            let id = self.editor.session.active_id();
            if let Some(gfx) = self.gfx.as_mut()
                && let Some(canvas) = gfx.canvases.get_mut(&id)
            {
                canvas.ensure_slots(&gfx.gpu.device, &gfx.gpu.queue, needed);
                // A recycled slot still holds the last layer's pixels.
                if let Some(slot) = slot {
                    canvas.clear_layer(&gfx.gpu.queue, slot);
                }
            }
        }
        self.request_redraw();
        true
    }

    /// Trace the artwork into cut or plot paths, as the trace outline dialog
    /// asks, and land them as the selection commands land theirs.
    ///
    /// **A thin caller**, like `path_from_selection`: `Editor::plan_trace`
    /// decides everything the model can, and what is here needs the device.
    /// The order is the rule: everything in the air is settled first (the
    /// stroke, the float, a Path tool draft, as `float_a_clip` settles it),
    /// then the coverage is read, then planned, then carried out. A draft
    /// landing after the plan would change the stack the plan was made
    /// against, and a stroke or a float would be read half done.
    ///
    /// The draws are baked as an export's are, so a shadow or an outline
    /// effect is traced with the layer that casts it. On success the dialog
    /// closes; a refusal leaves it up behind the notice, so the artist can
    /// change a setting and try again. With no device or no canvas there is
    /// nothing to read and nothing happens.
    fn trace_outline(&mut self) {
        self.finish_stroke();
        self.finish_transform();
        if self.editor.ui.tool == Tool::Path {
            self.editor.settle_path_tool_noting();
            self.drain_path_layers();
        }
        let form = self.editor.ui.trace;
        let id = self.editor.session.active_id();
        let base = self.editor.effect_slot_base();
        let frame = EffectFrame {
            active_index: self.editor.active_draw_index(),
            stroke: self.editor.stroke_style,
            stroke_live: self.editor.stroke.is_active(),
        };
        let stack = self.editor.trace_effected_draws(form.source);
        let Some(gfx) = self.gfx.as_mut() else { return };
        let Some(draws) = bake_stack(gfx, id, base, &stack, frame) else {
            return;
        };
        let Some(canvas) = gfx.canvases.get(&id) else {
            return;
        };
        let alpha = canvas.export_coverage(&gfx.gpu.device, &gfx.gpu.queue, &draws);
        // **Every refusal is added beside what is up, never over it.** Settling
        // a draft above may already have raised a notice (a draft abandoned),
        // and assigning the trace's own over it would throw that sentence
        // away. `carry_out_path_plan` assigns, which is right for the
        // selection commands that settle nothing, so its notice is taken back
        // out and added here instead.
        match self.editor.plan_trace(&alpha, form.source, &form.settings) {
            Ok(plan) => {
                let adds_a_layer = plan.adds_a_layer();
                let earlier = self.editor.notice.take();
                let landed = self.carry_out_path_plan(plan, adds_a_layer);
                let refused = std::mem::replace(&mut self.editor.notice, earlier);
                if let Some(refused) = refused {
                    self.editor.add_notice(refused);
                }
                if landed {
                    self.editor.ui.trace.open = false;
                }
            }
            Err(notice) => self.editor.add_notice(notice),
        }
        self.request_redraw();
    }

    /// Carry out what the Send to cutter dialog asked for, once.
    ///
    /// A send settles the stroke, the float and a Path tool draft exactly as
    /// [`Self::trace_outline`] does, so the paths read are the ones on screen,
    /// and then plans the job through the form's own `plan_job`, the same call
    /// the dialog's summary is drawn from. A refusal is the outcome and starts
    /// nothing. The worker owns the job it is handed, so a tab switched or
    /// closed while it runs changes nothing it sends.
    ///
    /// **This is the one place a real machine is opened.** Every test hands
    /// the worker an opener of its own.
    fn spend_cutter_request(&mut self) {
        use crate::cutter::{self, Link, Timing, Work};
        use crate::cutterdlg::CutterRequest;

        let Some(request) = self.editor.cutter_request.take() else {
            return;
        };
        let work = match request {
            CutterRequest::Stop => {
                self.editor.cutter.stop();
                self.request_redraw();
                return;
            }
            // One piece of work at a time; `begin` refuses a second as well,
            // and this keeps a send from settling a draft for nothing.
            CutterRequest::Check | CutterRequest::Send if self.editor.cutter.busy() => return,
            CutterRequest::Check => Work::Check,
            CutterRequest::Send => {
                self.finish_stroke();
                self.finish_transform();
                if self.editor.ui.tool == Tool::Path {
                    self.editor.settle_path_tool_noting();
                    self.drain_path_layers();
                }
                if self.editor.cutter.machine().is_none() {
                    self.editor.cutter.outcome =
                        Some(Err(crate::cutterdlg::NO_MACHINE.to_string()));
                    self.request_redraw();
                    return;
                }
                match self
                    .editor
                    .cutter
                    .plan_job(&self.editor.layers, &self.editor.doc)
                {
                    Ok(job) => Work::Send(job),
                    Err(refusal) => {
                        self.editor.cutter.outcome = Some(Err(refusal.sentence()));
                        self.request_redraw();
                        return;
                    }
                }
            }
        };
        // The machine is looked for again at the open, and a job goes only to
        // the model it was planned for: a cable moved between the plan and
        // the open must not send a Cameo's width to a Portrait.
        let chosen = self.editor.cutter.chosen.clone();
        let planned_for = match &work {
            Work::Check => None,
            Work::Send(job) => Some((job.machine().vendor, job.machine().product)),
        };
        let open: cutter::Opener = Box::new(move |log| {
            let devices = cutter::UsbPrint::detect();
            for line in cutter::found_lines(&devices) {
                log(line);
            }
            let device =
                cutter::pick(&devices, chosen.as_deref()).ok_or(cutter::LinkError::NotFound)?;
            let ids = device.machine().map(|m| (m.vendor, m.product));
            if planned_for.is_some() && planned_for != ids {
                return Err(cutter::LinkError::NotFound);
            }
            cutter::UsbPrint::open(&device.path).map(|link| Box::new(link) as Box<dyn Link + Send>)
        });
        let proxy = self.proxy.clone();
        self.editor.cutter.begin(work, open, Timing::REAL, move || {
            // The loop is gone once the window has closed. Nothing to do.
            let _ = proxy.send_event(Wake);
        });
        self.request_redraw();
    }

    fn add_layer(&mut self) {
        // A new layer takes the next slot, which is the one a float would be
        // previewing into. Put the picture down before the two can collide.
        self.finish_transform();
        // **The stack's own limits before the device's**, and the order is not
        // cosmetic. `add`'s two refusals that no slice can mend are a full stack
        // and a folder already at `MAX_DEPTH`; reserving ahead of them would
        // grow the texture array for a layer the model is about to decline —
        // 400 MB at 10000², never given back, and `ensure_slots` does not
        // shrink — and where the growth is what fails it would answer a full
        // stack with a sentence about graphics memory. That is the refusal
        // naming the wrong bound this codebase has already paid for once.
        //
        // The two conditions are the ones the retry arm below used to state, so
        // this is where they were rather than a second copy of them: hoisted,
        // that arm's "only where a slice is the plausible reason" becomes
        // automatic instead of restated. They are `LayerStack::add_refusal`'s
        // now rather than spelled out here, because a text placement and the
        // Text panel's Place button both have to agree with this and three
        // spellings of one rule is three chances to write it differently.
        if let Some(why) = self.editor.layers.add_refusal() {
            log::warn!("layer limit reached: {why:?}");
            return;
        }
        // **Before the add**, for the reason `install_import` reserves before it
        // opens: a stack holding a slice the texture array does not have is one
        // the composite indexes off the end of, and nothing here could put that
        // back. `try_ensure_slots` changes nothing at all on a refusal, so this
        // is a question and not a step.
        if let Err(refused) = self.reserve_a_slice() {
            self.editor.notice = Some(vram::slice_refused("a layer", &refused));
            return;
        }
        // Before the add, so a refusal records nothing. Every entry is `Kept`;
        // what makes this an undoable *add* is that the new layer is not among
        // them, so restoring this shape takes it back out — and the entry that
        // goes on the redo stack is the one that then holds it.
        let before = self.editor.layers.shape(self.editor.doc.layer_bytes());
        let slot = match self.editor.layers.add() {
            Some(slot) => slot,
            // A parked layer may be holding the last slice, so give the oldest
            // entries up and try once more — but **only where a slice is the
            // plausible reason**. `add`'s other two refusals are a full stack
            // and a folder at `MAX_DEPTH`, and on a dry pool this is exactly
            // where releasing would throw an artist's oldest edits away and
            // then refuse anyway; both are now refused above, before the
            // reservation, so a `None` here can only be the pool.
            //
            // The shape is not re-taken. A release touches the history and the
            // pool and never the stack, so the snapshot is still the one this
            // add is about to change.
            None if self.free_a_slot() => {
                let Some(slot) = self.editor.layers.add() else {
                    log::warn!("layer limit reached");
                    return;
                };
                slot
            }
            None => {
                log::warn!("layer limit reached");
                return;
            }
        };
        let needed = self.editor.layers.slot_capacity_needed();
        self.editor
            .history
            .record(Edit::new(EditKind::AddLayer, before));
        self.editor.mark_modified();

        let id = self.editor.session.active_id();
        let Some(gfx) = self.gfx.as_mut() else { return };
        let Some(canvas) = gfx.canvases.get_mut(&id) else {
            return;
        };
        canvas.ensure_slots(&gfx.gpu.device, &gfx.gpu.queue, needed);

        // A recycled slot still holds the deleted layer's pixels.
        canvas.clear_layer(&gfx.gpu.queue, slot);
    }

    /// Ask the device for the storage one more *painted* layer would need,
    /// changing nothing.
    ///
    /// One gate for [`Self::add_layer`] and [`Self::add_mask`], because they are
    /// the same question — both claim exactly one slice off the same pool — and
    /// guarding one and not the other is the asymmetry that gets forgotten. Both
    /// call it **before** their model change: a refusal here means the add did
    /// not happen, where a refusal after it would leave the stack naming a slice
    /// the array does not have.
    ///
    /// **What is reserved is a page of headroom, not a slice**, and the
    /// difference arrived with the tile atlas: a blank layer stores no tile and
    /// therefore costs nothing, so there is no slice left to refuse at the
    /// moment one is added. Refusing nothing would be worse than not asking,
    /// because the gate would go quiet exactly when the card is full — so
    /// `CanvasRenderer::try_ensure_slots` guarantees the pool holds enough free
    /// cells that the first stroke on the new layer cannot be the thing that
    /// meets the ceiling. It is idempotent, so sixty-four blank layers ask for
    /// one page and not sixty-four.
    ///
    /// `slot_capacity_after_one_claim` rather than `slot_capacity_needed() + 1`
    /// is now only what the ceiling assertion is stated against, since neither
    /// figure decides an allocation. See that method.
    ///
    /// With no graphics yet, before the first `resumed`, there is
    /// nothing to ask and nothing to refuse; the caller's own `self.gfx` check
    /// below is what stops the edit reaching a renderer that does not exist.
    fn reserve_a_slice(&mut self) -> Result<(), Vram> {
        let needed = self.editor.layers.slot_capacity_after_one_claim();
        let id = self.editor.session.active_id();
        let Some(gfx) = self.gfx.as_mut() else {
            return Ok(());
        };
        let Some(canvas) = gfx.canvases.get_mut(&id) else {
            return Ok(());
        };
        canvas.try_ensure_slots(&gfx.gpu.device, &gfx.gpu.queue, needed)
    }

    fn delete_layer(&mut self, index: usize) {
        self.delete_entries(&[index]);
    }

    /// Run a reorder and record it, if it moved anything.
    ///
    /// **Every route a reorder can take comes through here**: the two chevrons,
    /// and the Layers panel's drag by way of [`UiActions::reorder_layer`]. That
    /// is what makes the settling below one rule rather than two call sites that
    /// have to agree.
    ///
    /// The shape is snapshotted before the move and the entry recorded only
    /// where one happened — a `MoveLayer` row for a drop that changed nothing
    /// would be a step the artist could click and see nothing undo.
    fn record_move(&mut self, moved: impl FnOnce(&mut umber_core::LayerStack) -> bool) {
        // **The float goes down first, as it does for every other structural
        // edit here**, and this one needed an argument the others did not. A
        // reorder moves an entry in a `Vec` while a float is bound to a *slot*,
        // so the preview goes on naming the right slice whatever row it lands
        // in — which is why this used to settle nothing at all. What that cost
        // was the history: a `MoveLayer` recorded in the middle of a text
        // placement carries a shape naming the layer the placement made, so the
        // placement's own entry could not be recorded at its commit without
        // sitting above that shape and taking the layer out from under it. The
        // repair was to record the placement's entry at the *add* instead, which
        // works and makes Escape drain the redo stack for a gesture that changed
        // nothing. Settling here is what buys that back. See
        // `crate::editor::MadeLayer::before`.
        //
        // The cost is one frame's worth of surprise, and it is both controls:
        // a click on a chevron, or a row dragged in the Layers panel, with a box
        // in the air puts the picture down. Adding a layer, deleting one,
        // grouping and both mask commands have always done exactly that.
        //
        // **And the settle can itself move the rows this move names**, which is
        // the one thing it costs. Both callers hand over *positions* read while
        // the panel was drawn, and `finish_transform`'s `nowhere` gate takes a
        // placement's own layer back out — a block dragged entirely off the
        // canvas — so every row below it shifts by one and the reorder would act
        // on the layer next door. A stale reorder is refused rather than obeyed,
        // which is the rule `can_reorder` already keeps: a refusal changes
        // nothing at all, and the artist drags the row again. Comparing the
        // count is enough because removing a layer is the only way settling
        // touches the stack.
        //
        // **Nothing guards these two lines, and a critic proved it** by deleting
        // them and watching the whole suite stay green. Reaching this needs an
        // `EventLoopProxy` and therefore an event loop, and the scan below can
        // see the settle but not what follows it. Reasoned rather than measured,
        // and recorded as such rather than left to look tested.
        let rows = self.editor.layers.len();
        self.finish_transform();
        if self.editor.layers.len() != rows {
            return;
        }
        let before = self.editor.layers.shape(self.editor.doc.layer_bytes());
        if !moved(&mut self.editor.layers) {
            return;
        }
        self.editor
            .history
            .record(Edit::new(EditKind::MoveLayer, before));
        self.editor.mark_modified();
    }

    /// Delete every ticked layer.
    ///
    /// Written in terms of [`Self::delete_entries`], like the single delete, so
    /// the lock gate, the float being put down and the history being cleared
    /// are each stated once — a second delete that forgot one of the three is
    /// exactly the bug the "one gate per operation" rule exists to prevent.
    fn delete_picked_layers(&mut self) {
        let targets = self.editor.layers.targets();
        self.delete_entries(&targets);
    }

    /// Delete a set of entries, and everything inside any folder among them.
    ///
    /// **One call to `remove_many`, never a loop of single deletes**, and that
    /// is a correctness rule rather than tidiness. A folder's contents sit
    /// *below* it, so deleting one shifts every index beneath it; a loop —
    /// even one walking backwards, which is what this used to be — hands the
    /// next iteration an index that now names a different entry. Ticking a
    /// layer and a group above it deleted a third layer nobody chose, and
    /// because a delete cleared the undo history it could not be taken back —
    /// it can now, which makes this the wrong thing to rely on rather than the
    /// only thing standing between the bug and the artist.
    /// `LayerStack::remove_many` resolves the whole set against the stack as it
    /// stands before anything moves.
    fn delete_entries(&mut self, indices: &[usize]) {
        // **The one gate a lock has on deletion.** A lock that stopped strokes
        // and let the layer be thrown away would protect nothing worth
        // protecting.
        //
        // Over the whole subtree of everything named, so a folder's lock
        // protects what is inside it and a locked layer inside an unlocked
        // group stops the *group* being deleted — because deleting a folder
        // deletes its contents, and half a deletion is not a state to leave a
        // stack in.
        let locked = indices.iter().any(|i| {
            self.editor
                .layers
                .subtree(*i)
                .any(|j| self.editor.layers.effective_locked(j))
        });
        if locked {
            return;
        }
        self.finish_transform();
        // Snapshotted before the removal, because what comes back names the
        // entries that are about to go and cannot hold them until the stack has
        // handed them over.
        let before = self.editor.layers.shape(self.editor.doc.layer_bytes());
        let Some(gone) = self.editor.layers.remove_many(indices) else {
            return;
        };
        // **This is the whole of why deleting a layer no longer clears the
        // history.** The removed layers travel into the entry, and each owns
        // its texture slice and its mask's, so neither number can be handed to
        // the next layer that asks: every recorded patch goes on meaning the
        // pixels it was captured from, and the deleted layer's slice is left
        // holding exactly the picture an undo would want to put back. No copy,
        // no readback, no GPU work at all.
        self.editor
            .history
            .record(Edit::new(EditKind::DeleteLayer, before.with_removed(gone)));
        self.editor.mark_modified();
    }

    /// Put the ticked layers — or the selected one — into a new group.
    ///
    /// Costs the undo history nothing to record, for exactly the reason
    /// reordering does: no slot changes hands. A folder holds none at all, and
    /// the layers moving into it keep the slices they always had, so the entry
    /// is a shape and a name and nothing else.
    fn group_layers(&mut self) {
        // The float previews into a spare slice and is anchored to a layer's
        // slot; grouping moves that layer. Put it down first, exactly as adding
        // a layer does.
        self.finish_transform();
        let targets = self.editor.layers.targets();
        let before = self.editor.layers.shape(self.editor.doc.layer_bytes());
        if self.editor.layers.group(&targets).is_none() {
            log::warn!("nothing to group, or the stack is full");
            return;
        }
        self.editor
            .history
            .record(Edit::new(EditKind::Group, before));
        self.editor.mark_modified();
    }

    /// Give the selected layer a mask, filled opaque white so nothing about the
    /// picture changes until something is painted into it.
    fn add_mask(&mut self) {
        // The float's preview slice is taken from the same pool, so a mask
        // allocated under one would collide with it — exactly the reason
        // `add_layer` puts the picture down first.
        self.finish_transform();
        let index = self.editor.layers.active_index();
        if self.editor.layers.locked_at(index) {
            return;
        }
        // `add_mask`'s two refusals that no slice can mend, before the device is
        // asked, for the reason `add_layer` states at length: reserving ahead of
        // them grows the array for a mask the model will decline, and where the
        // growth is what fails it answers "this layer already has a mask" with a
        // sentence about graphics memory. `active_index` is always in range, so
        // the mask is the only one of the two that can fire here — the retry arm
        // below tested both because it also ran after a release.
        if self.editor.layers.mask_at(index).is_some() {
            return;
        }
        // Before the model change, exactly as `add_layer` does and through the
        // same gate. A mask is an ordinary slice of the same array, so it is the
        // same question and must not be the forgotten half of it.
        if let Err(refused) = self.reserve_a_slice() {
            self.editor.notice = Some(vram::slice_refused("a mask", &refused));
            return;
        }
        // The mask this layer has *now* — none — so restoring this shape takes
        // the new one off again and parks its slice in the entry that would put
        // it back.
        let before = self
            .editor
            .layers
            .shape_with_mask(index, self.editor.doc.layer_bytes());
        let slot = match self.editor.layers.add_mask(index) {
            Some(slot) => slot,
            // Retried after a release, never before one, and only where a slice
            // is the plausible reason — the other refusals here are "this layer
            // already has a mask" and an index off the end, neither of which a
            // released slice would mend and both of which would otherwise cost
            // the artist their oldest edits for nothing. The first is refused
            // above, before the reservation; the second cannot arise, because
            // `index` is `active_index`. So a `None` here can only be the pool.
            // The shape is not re-taken: a release never touches the stack.
            None if self.free_a_slot() => {
                let Some(slot) = self.editor.layers.add_mask(index) else {
                    return;
                };
                slot
            }
            None => return,
        };
        let needed = self.editor.layers.slot_capacity_needed();
        self.editor
            .history
            .record(Edit::new(EditKind::AddMask, before));
        self.editor.mark_modified();
        // Painting the mask is what the painter almost certainly wants next,
        // and the switch is one click away either way.
        self.editor.edit_target = umber_core::EditTarget::Mask;

        let id = self.editor.session.active_id();
        let Some(gfx) = self.gfx.as_mut() else { return };
        let Some(canvas) = gfx.canvases.get_mut(&id) else {
            return;
        };
        canvas.ensure_slots(&gfx.gpu.device, &gfx.gpu.queue, needed);
        // White, not cleared: a recycled slice holds the last layer's pixels,
        // and an empty mask would hide the layer outright. Since the tile atlas
        // this is a table write rather than a canvas-sized clear — full reveal
        // *is* a mask slot's empty value — so a new mask costs no storage at
        // all until somebody paints on it.
        canvas.fill_layer_white(&gfx.gpu.queue, slot);
    }

    /// Take the selected layer's mask off.
    ///
    /// The one structural edit that changes the picture — what the mask hid
    /// comes back — which is why it is `EditKind::RemoveMask` and not filed
    /// under deleting a layer.
    fn remove_mask(&mut self) {
        self.finish_transform();
        self.finish_stroke();
        let index = self.editor.layers.active_index();
        if self.editor.layers.locked_at(index) {
            return;
        }
        // The claim is *cloned* into the shape before the layer's own copy is
        // taken away, so the slice stays alive with the entry holding it. That
        // is what stopped this clearing the whole history: dropping the claim
        // here would put the number straight back on the free list, and a patch
        // recorded against it would be replayed into whatever inherited it.
        let before = self
            .editor
            .layers
            .shape_with_mask(index, self.editor.doc.layer_bytes());
        if self.editor.layers.remove_mask(index).is_none() {
            return;
        }
        self.editor.edit_target = umber_core::EditTarget::Layer;
        self.editor
            .history
            .record(Edit::new(EditKind::RemoveMask, before));
        self.editor.mark_modified();
    }

    fn handle_keys(&mut self, key: KeyCode, pressed: bool) -> bool {
        // Space, Escape and Enter are decided before the binding table is
        // consulted — but by the same suspension `resolve` answers to, which is
        // the whole of `shortcuts::direct`. Read that before changing anything
        // here: all three used to be claimed unconditionally, so Enter in the
        // Text module's caption field inserted a newline *and* committed the
        // floating text, and Escape in a typable rail threw away the float
        // behind it. Note "before the table", not "outside" it — Enter is
        // genuinely bindable and only shadowed while a draft or a float
        // stands; see `Direct`.
        match shortcuts::direct(key, pressed, shortcuts::suspended()) {
            // A held modifier with press *and* release meaning, which a
            // press-resolved table cannot express.
            Some(shortcuts::Direct::PanModifier) => {
                self.editor.space_down = pressed;
                return true;
            }
            // Escape abandons the outline being drawn, and then the floating
            // transform — the layer was never written to, so the move costs
            // nothing to throw away. Each is claimed only while it exists, so
            // Escape goes on reaching whatever else on the canvas wants it.
            Some(shortcuts::Direct::Abandon) => {
                if self.editor.ui.tool == Tool::Path
                    && self.editor.path_key(editor::PathKey::Abandon)
                {
                    return true;
                }
                if self.editor.cancel_selection_draft() {
                    return true;
                }
                if self.cancel_transform() {
                    return true;
                }
                // The points the Select tool chose, or the path the Transform
                // tool has a box round. After the outline and the float, which
                // are the gesture in hand where either is up.
                if self.editor.path_key_elsewhere(editor::PathKey::Abandon) {
                    return true;
                }
            }
            // Enter closes the outline, or puts the floating pixels down. Same
            // pair, same terms.
            Some(shortcuts::Direct::Finish) => {
                if self.editor.ui.tool == Tool::Path
                    && self.editor.path_key(editor::PathKey::Finish)
                {
                    return true;
                }
                if self.editor.selection_draft.is_some() {
                    self.editor.finish_selection();
                    return true;
                }
                if self.editor.float.is_some() {
                    self.finish_transform();
                    return true;
                }
            }
            // Backspace and Delete, claimed only where the Path tool took them.
            // Anywhere else they fall through to the table, where either may be
            // bound, exactly as before the tool existed.
            Some(shortcuts::Direct::Remove)
                if self.editor.ui.tool == Tool::Path
                    && self.editor.path_key(editor::PathKey::Remove) =>
            {
                return true;
            }
            // And where the Select or the Transform tool has points chosen.
            Some(shortcuts::Direct::Remove)
                if self.editor.path_key_elsewhere(editor::PathKey::Remove) =>
            {
                return true;
            }
            Some(shortcuts::Direct::Remove) | None => {}
        }
        if !pressed {
            return false;
        }

        let Some(action) = shortcuts::resolve(&self.bindings, key, self.modifiers) else {
            return false;
        };

        match action {
            Action::Save => self.file_command_from_key(FileCommand::Save),
            Action::SaveAs => self.file_command_from_key(FileCommand::SaveAs),
            // Only the dialog. The chord asks the question; it does not write a
            // file behind the artist's back.
            Action::Export => self.editor.export_form.open = true,
            Action::ExportPrintSheet => self.file_command_from_key(FileCommand::PrintSheet),
            // Only the dialog, for Export's reason.
            Action::SendToCutter => self.editor.open_cutter(),
            Action::ToggleSheetMarks => self.editor.toggle_sheet_marks(),
            // The answer matters only to `jump_history`, which has several
            // steps to abandon; one keystroke has nothing to stop.
            Action::Undo => self.undo_command(),
            Action::Redo => self.redo_command(),
            Action::Deselect => self.editor.deselect(),
            Action::Copy => self.copy_selection(),
            Action::Cut => self.cut_selection(),
            Action::Paste => self.paste(),
            Action::CutPathFromSelection => self.path_from_selection(umber_core::PathRole::Cut),
            Action::PlotPathFromSelection => self.path_from_selection(umber_core::PathRole::Plot),
            Action::TraceOutline => self.editor.open_trace(),
            Action::NewVectorLayer => self.add_vector_layer(),
            Action::FlipCanvasHorizontal => self.flip_canvas(umber_core::FlipAxis::Horizontal),
            Action::FlipCanvasVertical => self.flip_canvas(umber_core::FlipAxis::Vertical),
            Action::BrushTool => self.pick_tool(Tool::Brush),
            Action::EraserTool => self.pick_tool(Tool::Eraser),
            Action::SelectTool => self.pick_tool(Tool::Select),
            Action::TransformTool => self.pick_tool(Tool::Transform),
            Action::PathTool => self.pick_tool(Tool::Path),
            Action::EyedropperTool => self.pick_tool(Tool::Eyedropper),
            Action::PanTool => self.pick_tool(Tool::Pan),
            Action::ZoomTool => self.pick_tool(Tool::Zoom),
            Action::SwapColours => self.editor.swap_colors(),
            // Every temporary brush change goes through one table, so the
            // shortcut and the Brush tweaks rail cannot disagree about what
            // "a bit more" is worth — see `tweaks`. The
            // two size arms used to spell 1.15 here; that figure is now what
            // `STEP_PX` of the drag comes to, which is where it came from.
            Action::SizeDown
            | Action::SizeUp
            | Action::OpacityDown
            | Action::OpacityUp
            | Action::HardnessDown
            | Action::HardnessUp
            | Action::SpacingDown
            | Action::SpacingUp
            | Action::RoundnessDown
            | Action::RoundnessUp
            | Action::AirbrushDown
            | Action::AirbrushUp
            | Action::AngleDown
            | Action::AngleUp
            | Action::PickupDown
            | Action::PickupUp => {
                if let Some((tweak, steps)) = crate::tweaks::of_action(action) {
                    tweak.nudge(&mut self.editor.brush, steps);
                }
            }
            Action::FitView => self.editor.fit_view(),
            Action::ActualSize => self.editor.camera.zoom = 1.0,
            Action::ZoomIn => self.editor.zoom_by(ZOOM_KEY_STEP),
            Action::ZoomOut => self.editor.zoom_by(1.0 / ZOOM_KEY_STEP),
            Action::RotateViewLeft => self.editor.turn_by(-TURN_STEP),
            Action::RotateViewRight => self.editor.turn_by(TURN_STEP),
            Action::ResetRotation => self.editor.reset_turn(),
        }
        true
    }

    /// Undo as a command, from the keyboard or the Edit menu. With a path being
    /// drawn it takes the draft's last node off and the history is not
    /// touched, so nothing is committed and no redo is lost. `jump_history`
    /// steps through [`Self::undo`] directly: a row of the History module names
    /// an entry, and the draft is in none.
    fn undo_command(&mut self) {
        if !self.editor.path_key(editor::PathKey::Undo) {
            self.undo();
        }
    }

    /// [`Self::undo_command`]'s twin. With a draft up redo does nothing at all,
    /// which is what keeps the redo stack whole for after the draft.
    fn redo_command(&mut self) {
        if !self.editor.path_key(editor::PathKey::Redo) {
            self.redo();
        }
    }

    /// Choose a tool, putting any floating transform down on the way out.
    ///
    /// The per-frame invariant in `render` would catch this a frame later, but
    /// a shortcut that changes tool should have finished with the pixels by the
    /// time the next event arrives.
    fn pick_tool(&mut self, tool: Tool) {
        if tool != Tool::Transform {
            self.finish_transform();
        }
        self.editor.set_tool(tool);
    }

    /// Start or stop the brush-size drag — Alt held down with nothing else.
    ///
    /// **Alt with a button is the eyedropper, and this is Alt without one.**
    /// That is the whole of how the two are told apart, and it is why this is
    /// driven from `ModifiersChanged` while the eyedropper is driven from
    /// `MouseInput`: a press cancels the gesture (see there), so the click that
    /// picks a colour is never also a resize, and the resize never eats a
    /// press. Neither can happen without the other having been decided first.
    ///
    /// Refused while anything else is going on. A stroke or a pan is a gesture
    /// the pointer is already committed to, and changing the brush half way
    /// through a stroke would not affect the dabs already stamped anyway — the
    /// stroke paints with the brush it began with.
    fn set_brush_resize(&mut self, wanted: bool) {
        let start = wanted
            && self.editor.interaction == Interaction::Idle
            && !self.editor.stroke.is_active();
        if start == self.editor.brush_resize.is_some() {
            return;
        }
        // Anchored at once unless the artist has asked for the press to do it
        // — see `BrushResize`, which is where both preferences are decided.
        self.editor.brush_resize = start.then(|| {
            crate::editor::BrushResize::new(
                self.editor.cursor,
                self.editor.brush.size,
                self.editor.camera.zoom,
                self.editor.ui.resize_from_edge,
                !self.editor.ui.resize_needs_press,
            )
        });
        // The circle appearing and — more importantly — disappearing is a frame
        // nothing else would ask for.
        self.request_redraw();
    }

    /// What a press with the selection tool means: replace what is selected,
    /// add to it, take the new shape out of it, or keep only what both cover.
    ///
    /// **Shift adds, Ctrl — Command on macOS — subtracts, and the two together
    /// intersect.** Shift-to-add is universal and needs no defending. Subtract
    /// is the interesting half: Photoshop's and Krita's spelling of it is Alt,
    /// and Alt is not available here. It is already the eyedropper when a
    /// button goes down and the brush resize when one does not (see
    /// `set_brush_resize`), and the eyedropper is tested *before* the tool is
    /// consulted — so an Alt-drag with the selection tool in hand picks a
    /// colour today, and making it subtract instead would take a gesture away
    /// from every tool to give it to one. Ctrl is GIMP's binding for the same
    /// operation, so this is a convention somebody already has rather than one
    /// invented here, and Ctrl is otherwise unspoken for on a canvas press — it
    /// is the wheel's zoom modifier and nothing else. Intersect then follows
    /// for free: it is add-and-subtract together everywhere this is spelled,
    /// with Ctrl standing in for the Alt Umber cannot offer.
    ///
    /// **With no modifier held it is the tool options strip's setting**, which
    /// is what makes the operation reachable at all: a held key is not
    /// discoverable, cannot be listed and cannot be enumerated, so a modifier
    /// alone would leave three quarters of this feature to be guessed. It is
    /// still not in [`shortcuts`]'s rebindable table, deliberately — a held
    /// modifier is part of a *gesture*, not a command that could be fired from
    /// the keyboard — and the strip is where it is written down instead. A
    /// modifier overrides the setting for the one gesture rather than changing
    /// it, which is what every application spelling both does.
    ///
    /// Command is accepted alongside Control for the same reason
    /// `shortcuts::resolve` folds the two: winit reports it as Super, and a Mac
    /// keyboard has no Ctrl a hand reaches for.
    fn selection_op(&self) -> SelectionOp {
        combined_selection_op(
            self.modifiers.shift_key(),
            self.modifiers.control_key() || self.modifiers.super_key(),
            self.editor.ui.selection_op,
        )
    }

    /// Take one sample if the eyedropper is being dragged and has moved.
    ///
    /// Called once per frame, from [`Self::render`]. The throttle is the whole
    /// reason it exists — see [`Self::picked_at`] for the measurement — and the
    /// "has moved" half is what stops a press held still from paying a display
    /// refresh on every frame for as long as somebody thinks about it.
    ///
    /// **The release takes the last colour that was drawn, not a fresh read at
    /// the position let go of**, and that is decided rather than overlooked.
    /// The interaction leaves `Picking` before the next frame, so the last
    /// sample stands — which means what the swatch showed is what the artist
    /// keeps. A read on the release would be truer to where the pointer ended
    /// and would let the colour *change* at the moment of letting go, which is
    /// the same jump-at-pointer-up this codebase refuses everywhere else. The
    /// staleness it costs is at most one frame, and nobody reads a colour off a
    /// swatch during a flick.
    ///
    /// # This is a blocking `pick_colour` on the frame loop, on purpose
    ///
    /// CLAUDE.md's rule is that `pick_colour` and `read_layer_rect` block on
    /// the GPU and must never be called from the drawing loop. This is the one
    /// exception and it is worth stating rather than hoping nobody checks.
    ///
    /// **What the rule protects is a stroke, and a pick is not one.** It was
    /// written for a smudging brush, which needs the canvas colour on every
    /// frame *while dabs are being laid down* — `probe_canvas` is the
    /// non-blocking answer built for exactly that. A pick cannot coexist with a
    /// stroke: `Interaction` holds one value, and a press that resolves to
    /// `Press::Eyedropper` finishes any stroke in flight before it becomes
    /// `Picking`. Nothing is being painted, no dab is waiting on the frame, and
    /// the only thing stalling costs is the frame rate of a modal gesture the
    /// artist is holding a button down for.
    ///
    /// **`probe_canvas` is the obvious reuse and is the wrong instrument.** Its
    /// answer arrives a frame or two later, and its own docs say why that is
    /// free: a smudge is a trailing average by construction. An eyedropper is
    /// the opposite. The artist lets go when the swatch shows the colour they
    /// want, so a two-frame lag means letting go over the wrong pixel — the
    /// gesture would be *aimed* by a readout that is behind the hand.
    ///
    /// **What it costs has not been measured, and that is worth admitting**
    /// rather than putting a figure beside the two that were: it is a `CELLS`
    /// square render — 121 fragments, not one — a fresh texture and staging
    /// buffer per call, two submissions and a map and wait.
    /// `examples/measure-screenpick.rs` measures the desktop half and not this
    /// one. What the argument rests on is the shape and not the number.
    ///
    /// **And the shape widened, so say what it widened to.** This used to run
    /// only while a button was held. The loupe has to be on screen *before* the
    /// press — that is what the artist asked for — so it now runs on a hover
    /// too, whenever the eyedropper tool is in hand over the canvas and the
    /// pointer has moved since the last frame. Three things bound it, and each
    /// is load-bearing rather than incidental: it is one tool, chosen
    /// deliberately, during which nothing is painted;
    /// [`Interaction::allows_aim`] takes it off for every other gesture, so a
    /// pan with the eyedropper selected costs nothing; and a pointer held still
    /// pays nothing, because [`Self::picked_at`] skips a frame it has already
    /// read. A hover over the *margin* around a canvas smaller than the view
    /// reaches no pixel at all, and [`Self::sample_canvas`] answers that
    /// without touching the GPU.
    fn pick_this_frame(&mut self) {
        // A `match` and not two `==`s, which is CLAUDE.md's rule and is the one
        // this enum exists to be governed by: it was added *because* reading a
        // pixel and keeping it are different decisions, so a fourth answer must
        // fail the build rather than fall in with one of the three.
        let keep = match self.pick_aimed() {
            Aimed::No => {
                // Not picking, so nothing to remember. Cleared here rather than
                // at the release so that every path out of the gesture — a
                // release, a cancel, a second finger, a tab switch — is covered
                // by one line instead of by five that have to agree. The loupe
                // goes with it, for exactly that reason: it is a picture of a
                // gesture, so it must not outlive one.
                self.picked_at = None;
                self.editor.loupe = None;
                return;
            }
            Aimed::Hovering => false,
            Aimed::Dragging => true,
        };
        if self.picked_at == Some(self.pick_view()) {
            return;
        }
        self.picked_at = Some(self.pick_view());
        self.take_sample(keep);
    }

    /// Whether a pick is being *made* this frame, merely aimed, or neither.
    ///
    /// **A hover is a reading and not an edit**, which is the whole of why this
    /// answers three things rather than a `bool`. The loupe has to be there
    /// *before* the button goes down — "the colour you will select if you
    /// click" is the artist's own words for it — so the sample is taken while
    /// the eyedropper is merely in hand; but a hover must never write the
    /// painting colour, or crossing the window on the way to the Layers panel
    /// would repaint the swatch a hundred times.
    ///
    /// The drag is `Interaction::Picking`, which both ways in resolve to. The
    /// hover is the eyedropper *tool*: Alt with another tool in hand is
    /// deliberately not a hover, because Alt with no button is the brush
    /// resize, and a loupe over that gesture would be a second reading of a
    /// modifier that already means something else.
    ///
    /// The hover's rule is [`Editor::aiming_pick`], shared with
    /// `ui::aiming_cursor` so that the crosshair and the loupe cannot promise a
    /// colour in different places. It is the canvas alone — a hover over a
    /// docked panel would be offering a colour a press will not take there,
    /// because a press on a panel operates the panel. **The drag is not gated
    /// on it**, and that is the fix the artist asked for: once
    /// `Interaction::Picking` is in flight the pointer may cross onto the
    /// interface and off the window, and both read.
    fn pick_aimed(&self) -> Aimed {
        if self.editor.interaction == Interaction::Picking {
            return Aimed::Dragging;
        }
        let Some(gfx) = self.gfx.as_ref() else {
            return Aimed::No;
        };
        let around = editor::Surroundings {
            over_area: editor::over_egui_area(&self.editor, &gfx.egui_ctx, self.editor.cursor),
            focused: gfx.egui_ctx.input(|i| i.focused),
        };
        if self.editor.aiming_pick(around) {
            Aimed::Hovering
        } else {
            Aimed::No
        }
    }

    /// Take the colour under the cursor as the painting colour, now.
    ///
    /// The one route in, and it is reached three ways: the eyedropper tool's
    /// own press and Alt with any other tool both resolve to
    /// `gesture::Press::Eyedropper`; [`Self::pick_this_frame`] carries the drag
    /// that follows; and the pen's Alt-tap comes here from
    /// [`Self::pointer_released`] once [`gesture::is_tap`] has settled that the
    /// contact was a tap and not a brush-size drag.
    ///
    /// **That third one is a click and not a drag**, and it is the one
    /// asymmetry in this feature. A pen with Alt held resolves to
    /// `Press::ResizeBrush` at the press — it has to, or a tablet would have no
    /// way to resize a brush — so the pick is only decided at the release, by
    /// which time there is no gesture left to follow the pointer with. A pen
    /// user reaches the desktop half through the *tool* instead, where the
    /// press is an ordinary `Press::Eyedropper` and the drag is the drag. A
    /// mouse under "press to resize" (`UiState::resize_needs_press`) takes
    /// the pen's rule and the same click-not-drag with it.
    ///
    /// Where the pointer has left the window it reads the desktop; see
    /// [`syspick`], and note that this is a second source of *pixels* and not
    /// a second route to a colour, because both ends come back through
    /// `Color::from_srgb_u8` here.
    fn pick_now(&mut self) {
        self.picked_at = Some(self.pick_view());
        self.take_sample(true);
    }

    /// Everything that decides which pixel is under the pointer.
    fn pick_view(&self) -> (Vec2, umber_core::Camera, Vec2) {
        let ed = &self.editor;
        (ed.cursor, ed.camera, ed.canvas_pivot)
    }

    /// One read under the cursor: the loupe's picture, and — where `keep` — the
    /// painting colour.
    ///
    /// **One read serves both**, which is the rule the cut and the clipboard
    /// already keep for a readback. Over the canvas the loupe's middle texel
    /// *is* what `pick_colour` answers, because it is the same render; over the
    /// screen the colour comes from `syspick::sample` and the picture from
    /// `syspick::sample_patch`, and that pair is deliberate rather than
    /// wasteful — see [`Self::sample_screen`].
    fn take_sample(&mut self, keep: bool) {
        let seen = self.read_under_cursor();
        if keep && let Some(colour) = seen.as_ref().and_then(|s| s.taken) {
            self.editor.set_color(colour);
        }
        self.editor.loupe = seen;
    }

    /// What is under the cursor, wherever the pointer is.
    ///
    /// `None` is "there is nothing to show here", which is not the same as a
    /// [`loupe::Loupe`] whose `taken` is `None` — that one is a position that
    /// *was* read and holds no colour, a transparent document pixel or a
    /// coordinate on no monitor, and it still draws a loupe saying so.
    fn read_under_cursor(&mut self) -> Option<loupe::Loupe> {
        match self.pick_aim(self.editor.cursor) {
            // Off the window on a platform with no screen read, and now also
            // over Umber's own chrome there, since the two fail for one reason.
            // Silent: this runs on every frame of a drag, and a notice raised
            // per frame is not a refusal, it is a fault. Where the platform
            // sentence belongs is the tool options strip, *before* somebody
            // tries — see `ui::options_strip` and `syspick::outside_line`.
            syspick::Aim::Unreachable => None,
            // **The interface reads the screen, exactly as the desktop does.**
            // It used to read nothing, on the argument that a panel off the
            // screen surface is the theme's ink composited with whatever egui
            // drew over it. That is what an eyedropper is *for*: it takes the
            // colour you can see, and Umber's chrome is on the screen precisely
            // as another application's window is.
            syspick::Aim::Interface(x, y) | syspick::Aim::Desktop(x, y) => {
                Some(self.sample_screen(x, y))
            }
            syspick::Aim::Canvas => self.sample_canvas(),
        }
    }

    /// A block of the screen, and the colour at the middle of it.
    ///
    /// **One read, and the middle texel is the colour a release takes.** The
    /// first draft of this took two — `syspick::sample`'s `GetPixel` for the
    /// colour and `sample_patch`'s `BitBlt` for the picture — on the standing
    /// rule that `GetPixel` is what answers "nothing" for a position on no
    /// monitor where a `BitBlt` succeeds against nothing and hands back black.
    /// That rule was about the *blit* and `sample_patch` does not rest on it:
    /// it asks `MonitorFromPoint` per texel, which answers the question
    /// directly rather than by accident.
    ///
    /// The pair was **measured** at 9.0 ms a frame against 4.6 for one, so the
    /// loupe would have doubled the cost of a gesture that already existed —
    /// and the two reads are four milliseconds apart on a live desktop, so the
    /// colour kept and the picture around it came from different instants.
    /// `examples/measure-screenpick.rs` also drives the two against each other
    /// over the screen's corners, off both edges and far off every monitor, at
    /// the real block size so the centring is what is being checked: they agree
    /// everywhere, including on refusing.
    ///
    /// `sample` is the fallback for a `BitBlt` that failed outright, which is
    /// the one thing the block cannot report and the single pixel can.
    fn sample_screen(&self, x: i32, y: i32) -> loupe::Loupe {
        let patch = syspick::sample_patch(x, y, loupe::CELLS)
            .and_then(|texels| loupe::Patch::new(loupe::CELLS, texels));
        let middle = patch.as_ref().map(|p| p.middle());
        let rgb = match (&patch, middle) {
            (Some(patch), Some(m)) => patch.at(m, m),
            _ => syspick::sample(x, y),
        };
        loupe::Loupe {
            turn: umber_core::Turn::NONE,
            at: self.editor.cursor,
            // The desktop hands over sRGB bytes and the engine is linear
            // throughout, so this goes through the one door the clipboard and
            // the palette also use. Never a second `powf`.
            taken: rgb.map(|[r, g, b]| Color::from_srgb_u8(r, g, b, 255)),
            patch,
        }
    }

    /// The canvas half: the colour the document shows under the cursor, and its
    /// neighbours.
    ///
    /// Straight through `CanvasRenderer::pick_patch`, which reuses the screen
    /// composite pass — so the eyedropper, the flat PNG export and a smudging
    /// brush's canvas probe are all one piece of blend maths. Do not add a
    /// second path here.
    ///
    /// **The document rather than the screen, and that is why `Aim::Canvas` is
    /// still a separate answer** now that the interface reads the screen. This
    /// is the composite *before* the interface is drawn over it, at one texel
    /// per document pixel whatever the camera is doing — so a pick at 37% takes
    /// the pixel it names rather than whatever the sampler resolved several of
    /// them into, and the loupe magnifies the document rather than magnifying a
    /// magnification.
    ///
    /// Texels off the document are `None` rather than whatever the composite
    /// happens to hand back outside its own bounds, which is the same refusal
    /// the single-pixel read has always made — it declined a point outside the
    /// picture rather than sampling the edge.
    ///
    /// **A block that reaches no pixel at all is refused before the GPU is
    /// touched.** That is the margin around a canvas smaller than the view,
    /// which `pointer_over_canvas` calls the canvas and which a hover crosses
    /// constantly; the single-pixel read had that bounds test up front and it
    /// would have been quietly dropped by widening it to a block. Everything
    /// the reinstated one refuses would have come back masked to `None` by
    /// `from_document` anyway, so the picture is unchanged and what is saved is
    /// a render and a blocking readback per frame.
    fn sample_canvas(&mut self) -> Option<loupe::Loupe> {
        let doc = self.editor.screen_to_doc(self.editor.cursor);
        let size = self.editor.doc.size;
        let half = (loupe::CELLS / 2) as i32;
        let first = (doc.x.floor() as i32 - half, doc.y.floor() as i32 - half);
        let last = (
            first.0 + loupe::CELLS as i32 - 1,
            first.1 + loupe::CELLS as i32 - 1,
        );
        if last.0 < 0 || last.1 < 0 || first.0 >= size.x as i32 || first.1 >= size.y as i32 {
            return Some(loupe::Loupe {
                turn: self.editor.camera.turn,
                at: self.editor.cursor,
                taken: None,
                patch: None,
            });
        }

        let float = self.float_preview();
        let layers = self.baked_draws(float)?;
        let id = self.editor.session.active_id();
        let gfx = self.gfx.as_ref()?;
        let canvas = gfx.canvases.get(&id)?;
        let rgba = canvas.pick_patch(&gfx.gpu.device, &gfx.gpu.queue, &layers, doc, loupe::CELLS);

        // `first` — the document pixel the top-left texel stands for — is taken
        // above, where the empty-block refusal needs it too: `pick_patch` snaps
        // its camera to the middle of the pixel `doc` is in and maps texel `k`
        // to `floor(doc) + (k - CELLS / 2)`, so this is one subtraction rather
        // than a second copy of that mapping's rounding.
        let patch = loupe::Patch::from_document(
            loupe::CELLS,
            &rgba,
            first,
            (size.x as i32, size.y as i32),
        )?;
        let middle = patch.middle();
        Some(loupe::Loupe {
            turn: self.editor.camera.turn,
            at: self.editor.cursor,
            // Transparent means there is nothing to pick; taking it would
            // silently set the brush to black. So would a point outside the
            // picture, which `from_document` has already made `None`.
            taken: patch
                .at(middle, middle)
                .map(|[r, g, b]| Color::from_srgb_u8(r, g, b, 255)),
            patch: Some(patch),
        })
    }

    /// Where the pointer at `pos` is, as far as a pick is concerned.
    ///
    /// The readings are gathered here and the rule is [`syspick::aim`]'s, which
    /// is a pure function so that "on the picture is the canvas, elsewhere in
    /// the window is nothing, outside it is the desktop, and a build that
    /// cannot read the desktop says so" is testable on a machine with no second
    /// monitor and no window at all.
    ///
    /// **`pointer_over_canvas` is the reading that matters and it is the one
    /// the first draft left out.** `ui_owns_pointer` gates the *press*, and
    /// nothing asked again for the rest of the drag — so a pointer that left
    /// the canvas onto a panel went on picking, off a `screen_to_doc` that is a
    /// plain camera transform and happily maps a point over the Layers panel to
    /// a real document pixel. It is the same test `ui::aiming_cursor` uses to
    /// decide where the crosshair is drawn, which is what makes the mark and
    /// the behaviour agree.
    ///
    /// With no window there is nothing to be outside of and no layout to be
    /// over, so the canvas answers and then declines for want of a renderer.
    fn pick_aim(&self, pos: Vec2) -> syspick::Aim {
        let Some(gfx) = self.gfx.as_ref() else {
            return syspick::Aim::Canvas;
        };
        let size = gfx.window.inner_size();
        let client = Vec2::new(size.width as f32, size.height as f32);
        // `inner_position` is `Err` on the platforms that will not say — Wayland
        // and Android — and `aim` reads that `None` as "nothing outside the
        // window can be placed, so nothing outside it can be read". That is the
        // same answer `DESKTOP_READABLE` gives on those platforms, which is why
        // there is no second guard here: two conditions that must agree is one
        // more than there needs to be.
        let origin = gfx.window.inner_position().ok().map(|p| (p.x, p.y));
        syspick::aim(
            pos,
            self.editor.pointer_over_canvas(pos),
            client,
            origin,
            syspick::DESKTOP_READABLE,
        )
    }

    /// Write the whole layered document out, and remember where it went.
    ///
    /// Returns whether a file was actually written, which is what lets the
    /// close prompt treat a cancelled dialog as "not yet" rather than as
    /// permission to discard the document.
    ///
    /// `always_ask` is Save as…: the file is chosen even when the document
    /// already has one.
    /// Drop any autosave capture reading `id`, because what it is reading is
    /// about to stop being what the document holds.
    ///
    /// Called wherever an autosave could otherwise finish *after* something
    /// that supersedes it: an explicit Save, a resize, a document closing.
    ///
    /// The rule itself is [`crate::autosave::interrupt`]'s, in the module that
    /// owns both halves of it and can be driven by a test; all this does is
    /// reach the canvases, which is the one thing that needs `self`. It hands
    /// over the **map** rather than a canvas it looked up, so the id it names
    /// and the renderer that is cancelled cannot come apart.
    fn stop_autosave_of(&mut self, id: DocId) {
        let canvases = self.gfx.as_mut().map(|gfx| &mut gfx.canvases);
        crate::autosave::interrupt(&mut self.editor.autosave, canvases, id);
    }

    /// Save what is unsaved before a file picker goes up, where the picker is
    /// another application in front of this one. It blocks the thread
    /// [`Self::suspended`] would have saved from.
    fn save_before_picker(&mut self) {
        if cfg!(target_os = "android") {
            self.save_before_background();
        }
    }

    /// A command that raises a file picker.
    fn file_command(&mut self, command: FileCommand) {
        match command {
            FileCommand::Save => {
                self.save_document(false);
            }
            FileCommand::SaveAs => {
                self.save_document(true);
            }
            FileCommand::PrintSheet => self.export_print_sheet(),
        }
    }

    /// Android delivers a key from inside the read of its input queue, and a
    /// picker has to read that queue itself while it is up. So there the command
    /// waits for the frame the key asks for.
    fn file_command_from_key(&mut self, command: FileCommand) {
        if cfg!(target_os = "android") {
            self.queued_file_command = Some(command);
        } else {
            self.file_command(command);
        }
    }

    /// Get every unsaved document off the graphics card and to the autosave's
    /// writer, before the platform stops running us.
    ///
    /// Android may end an application in the background whenever it wants the
    /// memory, and says nothing when it does. So the autosave's clock is not
    /// waited for here. Bounded, because Java's interface thread is waiting for
    /// this one: a document too large to read back in time is left part read,
    /// and goes on from there if the artist comes back.
    ///
    /// The pixels are the layers' own, so a floating transform is written as it
    /// was before it was lifted, which is a whole picture and not a broken one.
    fn save_before_background(&mut self) {
        const LIMIT: std::time::Duration = std::time::Duration::from_millis(1500);
        let Some(gfx) = self.gfx.as_mut() else { return };
        let started = std::time::Instant::now();
        self.editor.autosave.all_due(started);
        loop {
            let mut encoder =
                gfx.gpu
                    .device
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("background-save"),
                    });
            crate::autosave::drive(
                &mut self.editor,
                &gfx.gpu,
                &mut gfx.canvases,
                &mut encoder,
                true,
            );
            gfx.gpu.queue.submit(Some(encoder.finish()));
            // Every document that was due has been handed over.
            if !self.editor.autosave.capturing() {
                return;
            }
            if let Some(notice) =
                crate::autosave::collect(&mut self.editor, &gfx.gpu, &mut gfx.canvases)
            {
                self.editor.notice = Some(notice);
            }
            if started.elapsed() > LIMIT {
                log::warn!("left for the background with a document still being read back");
                return;
            }
        }
    }

    fn save_document(&mut self, always_ask: bool) -> bool {
        // The floating pixels are not in any layer yet, so a save that ran
        // round them would write a file that disagreed with the screen. Put
        // them down first, which is what the artist meant by saving.
        self.finish_transform();
        self.save_before_picker();
        let id = self.editor.session.active_id();
        // An autosave already reading this document would land on the file
        // about to be written, a stroke or two behind it. The explicit save
        // wins: it is the one the painter asked for.
        self.stop_autosave_of(id);
        let existing = self.editor.session.active_tab().path.clone();
        let path = match existing {
            Some(path) if !always_ask => path,
            existing => {
                let suggested = match &existing {
                    Some(path) => path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default(),
                    None => suggested_name(self.editor.session.active_title()),
                };
                let Some(picked) = crate::filedialog::FileDialog::new()
                    .set_title(if always_ask {
                        "Save document as"
                    } else {
                        "Save document"
                    })
                    .add_filter("OpenRaster document", &[docformat::EXTENSION])
                    .set_file_name(suggested)
                    .save_file()
                else {
                    return false;
                };
                with_extension(picked)
            }
        };

        let name = file_name_of(&path);
        let size = self.editor.doc.size;
        let rect = PixelRect {
            x: 0,
            y: 0,
            width: size.x,
            height: size.y,
        };

        // Before the scope below, because it wants `&mut self` and everything in
        // there is a borrow. A float has already been put down by the caller, so
        // there is no preview slice to substitute.
        let Some(merged_draws) = self.baked_draws(None) else {
            return false;
        };

        // Scoped so every borrow of the editor and the GPU is released before
        // the outcome is acted on, which needs `&mut self`.
        let outcome = {
            let Some(gfx) = self.gfx.as_ref() else {
                return false;
            };
            let Some(canvas) = gfx.canvases.get(&id) else {
                return false;
            };
            let stack = self.editor.layers.layers();

            // **Nothing canvas-sized is read here.** Every layer, every mask and
            // the flattened preview are `Canvas::Deferred`, and `SaveSource`
            // below reads exactly one of them at a time as the archive reaches
            // it. Holding them all was 16 MB each at 2048² and 400 MB each at
            // the canvas `docs/perf/formats-and-host-memory.md` §10.2 argues
            // from, where a twenty-four-slice document came to ten gigabytes for
            // as long as the save took.
            //
            // `read_layer_rect` still blocks and is still called once per slice,
            // which is why this is only ever reached from an explicit Save and
            // never from the drawing loop. What changed is when, not how often.
            //
            // A folder holds no slice and is never asked about — `SaveLayer::
            // folder` writes it as a nested `<stack>` with no `src`. Kept in
            // step with the stack positionally rather than filtered out, because
            // `doc.active`, the history's positions and `SaveSource`'s own
            // indices all count every entry.
            let layers: Vec<SaveLayer<'_>> = stack
                .iter()
                .map(|layer| {
                    save_layer(
                        layer,
                        Canvas::Deferred,
                        layer.mask().map(|_| Canvas::Deferred),
                    )
                })
                .collect();
            let mut source = SaveSource {
                canvas,
                gpu: &gfx.gpu,
                rect,
                slots: stack.iter().map(umber_core::Layer::slot).collect(),
                masks: stack.iter().map(umber_core::Layer::mask).collect(),
                merged_draws,
            };

            // The undo history, resolved against the stack it belongs to. No
            // GPU work: the patches have been in memory since they were
            // captured at commit time, so this adds nothing to the blocking
            // readbacks above. `SaveHistory::new` refuses outright if any patch
            // names a slot no layer holds, which cannot happen from here —
            // a deleted layer's slice is parked in the entry that could put it
            // back, and an entry naming one is cut out of the file — and is
            // checked anyway because a patch replayed into the wrong layer is
            // far worse than no saved history at all.
            let history = self
                .editor
                .ui
                .save_history
                .then(|| docformat::SaveHistory::new(&self.editor.history, &self.editor.layers))
                .flatten();

            docformat::save_from(
                &path,
                &SaveDocument {
                    size,
                    layers: &layers,
                    active: self.editor.layers.active_index(),
                    background: self.editor.doc.background,
                    dpi: self.editor.doc.dpi,
                    marks: self.editor.doc.saved_marks(),
                    merged: Canvas::Deferred,
                    history,
                },
                &mut source,
            )
            .map_err(|e| e.to_string())
            // Where a picker's answer is not a place on this machine's own
            // disk, the file is not saved until it has been put there.
            .and_then(|warnings| crate::filedialog::deliver(&path).map(|()| warnings))
        };

        match outcome {
            Ok(warnings) => {
                log::info!(
                    "saved {} — {} × {}, {} layer(s)",
                    path.display(),
                    size.x,
                    size.y,
                    self.editor.layers.len(),
                );
                self.editor.mark_saved(path);
                // The document has just been written, so its autosave clock
                // starts again from here. Without this the very next brush
                // stroke would trigger a full autosave of a document saved a
                // second ago.
                self.editor.autosave.defer(id, std::time::Instant::now());
                // Anything the format could not carry exactly is said out loud,
                // for the same reason an import says what it dropped.
                if !warnings.is_empty() {
                    self.editor.notice = Some(Notice {
                        title: format!("“{name}” saved with changes"),
                        lines: warnings.iter().map(ToString::to_string).collect(),
                    });
                }
                true
            }
            Err(error) => {
                log::error!("could not save {}: {error}", path.display());
                self.editor.notice = Some(Notice {
                    title: format!("Could not save “{name}”"),
                    lines: vec![error],
                });
                false
            }
        }
    }

    /// Write every open document that holds work, and say whether all of them
    /// went.
    ///
    /// Each is switched to before it is saved. `save_document` reads the live
    /// document out of the editor, and a background document's state is parked
    /// in its tab — but it is also the only honest thing to do: a file dialog
    /// asking where to put a painting the painter cannot see is asking about
    /// the wrong one. The tab in front at the end is the last one saved, or the
    /// one that could not be, which is the one worth being left looking at.
    fn save_every_document(&mut self) -> bool {
        for index in self.editor.unsaved_documents() {
            self.switch_document(index);
            if !self.save_document(false) {
                return false;
            }
        }
        true
    }

    /// Flatten the visible stack and write it out in the format the export
    /// dialog settled on.
    ///
    /// The pixels come from `export_rgba` — the screen composite pass with an
    /// export flag — and nothing here flattens anything. That is the whole
    /// reason a white-backed document exports opaque and a transparent one
    /// keeps its alpha without this function knowing a `Background` exists: the
    /// background composites under the stack *inside* that pass.
    ///
    /// Encoding and writing happen here, on the event loop, exactly as an
    /// explicit Save's blocking readback does. It is not threaded, and that is
    /// a decision rather than an omission: the file dialog immediately above
    /// blocks the application anyway, no stroke can be in flight (the
    /// transform is committed and the pointer is on a menu), and a threaded
    /// encode would have to hold a copy of the whole picture and report its
    /// failure into a document that may by then be a different one. The
    /// autosave threads its writer because *nobody asked for it*; this one was
    /// asked for.
    fn export(&mut self, options: umber_core::ExportOptions) {
        self.finish_transform();
        let id = self.editor.session.active_id();
        let suggested =
            export::default_file_name(self.editor.session.active_title(), options.format);
        // Asked before the dialog, so a document with no renderer does not open a
        // file picker only to find there is nothing to write. The renderer and the
        // draw list are both taken *after* it — see below.
        if self
            .gfx
            .as_ref()
            .is_none_or(|g| !g.canvases.contains_key(&id))
        {
            return;
        }

        self.save_before_picker();
        let Some(picked) = crate::filedialog::FileDialog::new()
            .set_title(format!("Export {}", options.format.label()))
            .add_filter(options.format.filter(), options.format.extensions())
            .set_file_name(suggested)
            .save_file()
        else {
            return;
        };
        // The format is the dialog's, so a name that disagrees with it is
        // reported rather than obeyed — a filename must not overrule a control
        // the artist just set. See `export::target`.
        let target = export::target(&picked, options.format);
        let name = file_name_of(&target.path);

        // Effects included, or the exported file is not the picture on the screen
        // — see `App::baked_draws`. Between the dialog and here nothing has
        // touched a pixel, so a bake is a comparison unless a shadow was still
        // stale when the dialog opened.
        let Some(layers) = self.baked_draws(None) else {
            return;
        };
        let Some(gfx) = self.gfx.as_ref() else { return };
        let Some(canvas) = gfx.canvases.get(&id) else {
            return;
        };
        let pixels = canvas.export_rgba(&gfx.gpu.device, &gfx.gpu.queue, &layers);
        let size = self.editor.doc.size;

        let written = export::encode(&pixels, size.x, size.y, &options)
            .map_err(|e| e.to_string())
            .and_then(|bytes| {
                // `docformat`'s atomic write, not a second temp-and-rename: an
                // export that dies halfway must not replace a good file with a
                // truncated one either.
                docformat::write_encoded(&target.path, &bytes).map_err(|e| e.to_string())?;
                crate::filedialog::deliver(&target.path)?;
                Ok(bytes.len())
            });

        match written {
            Ok(bytes) => {
                log::info!(
                    "exported {} — {} × {} as {}, {bytes} bytes",
                    target.path.display(),
                    size.x,
                    size.y,
                    options.format.label(),
                );
                // Said out loud, because it is the one thing about this export
                // the artist did not choose. Silence would leave them looking
                // for a file under the name they typed.
                if let Some(named) = target.named {
                    self.editor.notice = Some(Notice {
                        title: format!("Exported as “{name}”"),
                        lines: vec![format!(
                            "The name given ended in .{} but {} was the format chosen, so \
                             {}'s own extension was added.",
                            named.extension(),
                            options.format.label(),
                            options.format.label(),
                        )],
                    });
                }
            }
            Err(error) => {
                log::error!("could not export {}: {error}", target.path.display());
                self.editor.notice = Some(Notice {
                    title: format!("Could not export “{name}”"),
                    lines: vec![error],
                });
            }
        }
    }

    /// Ask for a file and write the print sheet into it: the flattened picture
    /// as a one-page PDF at the document's physical size, with the registration
    /// marks where the cutter will look for them. See `umber_core::printsheet`.
    ///
    /// The same route as [`App::export`], for the same reasons: the float is put
    /// down first, the pixels are the screen composite with effects baked in,
    /// and the file lands whole or not at all through `docformat::write_with`.
    fn export_print_sheet(&mut self) {
        use umber_core::printsheet;
        self.finish_transform();
        let id = self.editor.session.active_id();
        let suggested = printsheet::default_file_name(self.editor.session.active_title());
        if self
            .gfx
            .as_ref()
            .is_none_or(|g| !g.canvases.contains_key(&id))
        {
            return;
        }

        self.save_before_picker();
        let Some(picked) = crate::filedialog::FileDialog::new()
            .set_title("Export print sheet")
            .add_filter("PDF", &["pdf"])
            .set_file_name(suggested)
            .save_file()
        else {
            return;
        };
        // Not every platform's save dialog appends the filter's extension.
        let path = printsheet::with_pdf_extension(&picked);
        let name = file_name_of(&path);

        let Some(layers) = self.baked_draws(None) else {
            return;
        };
        let Some(gfx) = self.gfx.as_ref() else { return };
        let Some(canvas) = gfx.canvases.get(&id) else {
            return;
        };
        let pixels = canvas.export_rgba(&gfx.gpu.device, &gfx.gpu.queue, &layers);
        let doc = &self.editor.doc;
        // Only marks the model accepts for this page, which is what the canvas
        // overlay draws too: a flag a file set against a page too small for it
        // prints no marks rather than marks in the wrong place.
        let marks = doc
            .marks
            .then(|| umber_core::sheet::Marks::for_document(doc).ok())
            .flatten();
        let sheet = printsheet::Sheet {
            size: doc.size,
            dpi: doc.dpi,
            rgba: &pixels,
            marks,
        };

        let written = docformat::write_with(&path, |file| {
            printsheet::write(&mut std::io::BufWriter::new(file), &sheet).map_err(Into::into)
        })
        .map_err(|e| e.to_string())
        .and_then(|()| crate::filedialog::deliver(&path));

        match written {
            Ok(()) => {
                log::info!("exported a print sheet to {}", path.display());
                let mut lines = vec![
                    crate::filedialog::shown(&path),
                    "Print it at actual size (100%), with no fit to page, or the cuts will not line up."
                        .to_string(),
                ];
                if marks.is_none() {
                    // Two different situations and two different remedies. The
                    // second should be unreachable through the interface, since
                    // the File menu's switch refuses a page too small for the
                    // marks; a file, or a resize after the switch, can still
                    // leave the flag set against such a page, and saying "switch them on" to somebody whose
                    // marks are already on would send them round in a circle.
                    lines.push(if doc.marks {
                        "This page cannot hold registration marks, so none were printed."
                            .to_string()
                    } else {
                        "This document has no registration marks. Switch them on in the File menu to print and cut."
                            .to_string()
                    });
                }
                self.editor.notice = Some(Notice {
                    title: "Print sheet exported".to_string(),
                    lines,
                });
            }
            Err(error) => {
                log::error!("could not export {}: {error}", path.display());
                self.editor.notice = Some(Notice {
                    title: format!("Could not export “{name}”"),
                    lines: vec![error],
                });
            }
        }
    }

    fn render(&mut self) {
        // Before the interface is built, so an answer that arrived while the
        // loop was asleep is on screen in the frame the wake-up produced rather
        // than in the one after it.
        self.editor.updates.poll(std::time::Instant::now());

        // And for the same reason: a document whose worker finished while the
        // loop was asleep becomes a document in the frame its wake produced.
        // The GPU half of the open happens here, on the drawing thread, which
        // is the only one with a device -- and is free, being the 0 ms end of
        // the measurement in `loading.rs`.
        self.collect_loading();

        // And the cutter's worker: a stage, a log line or the outcome that
        // arrived while the loop slept is drawn in the frame its wake asked for.
        self.editor.cutter.pump();

        // What the panic hook is allowed to say about the artist's documents.
        // The hook cannot borrow the editor — it has no reference to one, and
        // the frame that panicked may be halfway through changing it — so the
        // answer is kept in a snapshot beside it. Sitting on the drawing path
        // is only defensible because this reduces the tab strip to one number
        // first and returns without allocating while that number is unchanged,
        // which is every frame but the handful where something opened, closed,
        // was saved or was painted on. See `crash::note_documents`.
        crash::note_documents(&self.editor.session);

        // Re-arm the lift's one notice the moment the layer, the tool or the
        // document it was about stops being the one in hand. Three reads and a
        // comparison, so it costs the drawing path nothing.
        self.lift_notice.observe(self.lift_key());

        // And the Path tool's pick, for the same reason and in the same place:
        // an undo, a layer deleted or a tab switched since the last frame may
        // have moved the path it names. Before the interface is built, so no
        // frame draws a pick over a path it no longer means. A comparison, and
        // it allocates nothing.
        self.editor.follow_path_ground();

        // Also before the interface is built, and that is the whole point: a
        // slot is a slice of *one* document's texture array, so the frame after
        // a tab switch would otherwise draw the new document's rows wearing the
        // old one's pictures for the same slot numbers. `thumbs::request` runs
        // after the UI — it needs the frame's encoder — which is too late to be
        // the only place this is asked.
        self.editor.thumbs.follow(self.editor.session.active_id());

        // The eyedropper's drag, at most once a frame — which is where the
        // sample belongs rather than on the pointer event, because a read of
        // the desktop costs a whole display refresh and a read of the canvas
        // blocks on the GPU. `Self::picked_at` has the figures. Before the
        // interface is built, so the swatch this frame draws is the colour
        // under the pointer *now* rather than the one from the frame before.
        //
        // Yes, this puts a blocking `pick_colour` on the frame loop, which
        // CLAUDE.md forbids. `pick_this_frame`'s docs have the whole argument —
        // the short of it is that the rule protects a *stroke*, a pick cannot
        // coexist with one, and `probe_canvas`'s two-frame lag is exactly wrong
        // for a gesture whose readout is what the hand aims by.
        self.pick_this_frame();

        let Some(gfx) = self.gfx.as_mut() else { return };
        gfx.follow_window();
        if gfx.surface.is_none() {
            self.editor.perf.stop(perf::Stop::Away);
            return;
        }

        // How this frame is to be drawn, which outside a measurement is always
        // `Plan::SHIPPED`: see `perf`. What the chip has finished is handed over
        // first, because a run closes a row on the frame that begins.
        if let Some(clock) = &mut gfx.gpu_clock {
            while let Some(done) = clock.finished() {
                self.editor
                    .perf
                    .finished(done.serial, done.submitted, done.at);
            }
        }
        let now = std::time::Instant::now();
        let mut marks = perf::Marks::start(now);
        let plan = self.editor.begin_frame(
            now,
            (gfx.config.width, gfx.config.height),
            gfx.window.scale_factor() as f32,
        );

        // Restyling walks the whole style struct, so only do it when the theme
        // actually changed rather than every frame.
        let wanted = self.editor.palette();
        if self.applied_theme != Some(wanted) {
            theme::apply(&gfx.egui_ctx, &wanted);
            self.applied_theme = Some(wanted);
        }

        // --- UI ---
        // `Context::run_ui` discards the closure's return value, so the panel's
        // output is captured out of it instead.
        let editor = &mut self.editor;
        let mut actions = ui::UiActions::default();
        let mut canvas_rect = egui::Rect::ZERO;
        let full_output = if plan.interface {
            let raw_input = gfx.egui_state.take_egui_input(&gfx.window);
            gfx.egui_ctx.run_ui(raw_input, |ui| {
                let out = ui::draw(ui, editor);
                actions = out.actions;
                canvas_rect = out.canvas_rect;
            })
        } else {
            // Measuring what is left without it. The input waits for the next
            // frame that has one, so no release is lost.
            egui::FullOutput {
                pixels_per_point: editor.pixels_per_point,
                ..Default::default()
            }
        };

        let egui::FullOutput {
            platform_output,
            textures_delta,
            shapes,
            pixels_per_point,
            viewport_output,
        } = full_output;
        // Read before the output is handed over, because it is moved. This is
        // *what the interface asked for this frame* — `ui::pen_cursor` is the
        // only thing that ever asks for `None` — so the state runs the same way
        // it does for every other cursor: derived per frame, never remembered.
        //
        // Focus is deliberately *not* re-tested here. It is folded into the
        // request, in `Editor::pen_dot`, and testing it a second time on this
        // side is what let the two disagree: the request said "none" while the
        // platform call was skipped, so nothing ever put the arrow back. One
        // condition, and the platform call happens exactly when the frame asked
        // for no cursor.
        let hide_cursor = platform_output.cursor_icon == egui::CursorIcon::None;
        gfx.egui_state
            .handle_platform_output(&gfx.window, platform_output);
        // …and after, because egui-winit's own attempt goes first and, on
        // Windows under a pen, quietly does nothing. See `syscursor`: winit
        // hides the cursor only while a flag that legacy mouse messages alone
        // ever set is on, and a pen produces none of those. Called every frame
        // the answer is still "none" rather than on the change, so there is
        // nothing here to get stuck.
        if hide_cursor {
            syscursor::hide_now();
        }
        // Observation only, and the answer this frame acted on rather than a
        // second reading of it — the rule every column of Settings → Input &
        // pen lives by. It is the one place "Umber never asked" and "Umber
        // asked and the platform ignored it" can be told apart, on a machine
        // that actually has a tablet.
        //
        // `obscured` is what makes the row worth reading at all. egui's
        // `layer_id_at` answers the *modal's* layer for every point in the
        // window while one is open — not a hit test, see `over_egui_area` — so
        // `pen_dot` correctly declines everywhere, and every frame the user can
        // actually see this pane on is a frame that says nothing about the pen.
        // Recording those would pin the row to one answer for ever.
        let obscured = gfx.egui_ctx.memory(|m| m.top_modal_layer().is_some());
        self.editor.input.note_cursor(hide_cursor, obscured);
        // Importing a brush, a palette or a theme starts from a dialog, and on
        // Android its picker is another application. Nothing in the interface
        // can save first, so the work is saved as the dialog goes up.
        if cfg!(target_os = "android") && obscured && !self.was_obscured {
            self.editor.autosave.all_due(std::time::Instant::now());
        }
        self.was_obscured = obscured;

        // What egui itself wants next, which is the *only* thing that should
        // schedule a frame with no input behind it.
        //
        // This used to be missing, and `window_event` used to request a redraw
        // whenever egui-winit set `repaint`. egui-winit sets it for
        // `RedrawRequested` — so painting a frame asked for another one, for
        // ever. `ControlFlow::Wait` never got to wait: the app burned a fifth
        // of a core sitting still, vsync being the only thing holding it back.
        self.repaint_at = viewport_output
            .get(&gfx.egui_ctx.viewport_id())
            .and_then(|out| {
                if out.repaint_delay.is_zero() {
                    gfx.window.request_redraw();
                    None
                } else {
                    // `Duration::MAX` is egui's "nothing pending"; anything
                    // shorter is an animation asking to be continued.
                    std::time::Instant::now().checked_add(out.repaint_delay)
                }
            });

        // egui works in points; the canvas works in physical pixels.
        self.editor.pixels_per_point = pixels_per_point;
        // With no interface there is no rectangle, and the last one stands.
        if plan.interface {
            self.editor.canvas_pivot = Vec2::new(
                canvas_rect.center().x * pixels_per_point,
                canvas_rect.center().y * pixels_per_point,
            );
            self.editor.canvas_size = Vec2::new(
                canvas_rect.width() * pixels_per_point,
                canvas_rect.height() * pixels_per_point,
            );
        }

        // A layer the Path tool made still holds whatever tiles the last layer
        // in that slot left, as every new layer does until it is wiped. The
        // tool can land a path from the rail, inside the interface just built,
        // so this is after it and before anything reads a slice: the autosave
        // and the composite below. By document, because a tab switch can land
        // a path in the document it is leaving.
        wipe_new_layers(&mut self.editor, gfx);

        // Tessellation and egui's texture uploads happen *before* the surface
        // is acquired, because every path below this can decide not to draw the
        // frame — a resize, a minimise, a lost swapchain.
        //
        // A skipped frame used to drop `textures_delta` on the floor. egui
        // sends a whole image when the font atlas is created and only the new
        // region as glyphs are added to it, so losing the first delta leaves
        // egui-wgpu with a partial update for a texture it never allocated —
        // which it meets with `.expect("Tried to update a texture that has not
        // been allocated yet.")`. Resizing the window while a new glyph is
        // rasterised was enough.
        marks.mark(perf::Phase::Interface, std::time::Instant::now());
        let paint_jobs = gfx.egui_ctx.tessellate(shapes, pixels_per_point);
        for (id, delta) in &textures_delta.set {
            gfx.egui_renderer
                .update_texture(&gfx.gpu.device, &gfx.gpu.queue, *id, delta);
        }

        marks.mark(perf::Phase::Tessellate, std::time::Instant::now());

        // Again, because a file picker opened from the interface above can have
        // cost this frame the window it started with.
        gfx.follow_window();

        // A reconfigure an earlier frame asked for and could not do itself,
        // paid here — before anything is acquired, which is the whole point of
        // deferring it. See `swapchain`.
        if gfx.reconfigure_pending {
            gfx.reconfigure_surface();
        }

        // What wgpu answered, reduced to something `swapchain::plan` can
        // decide on. Nothing is decided in these arms: which of them keeps its
        // texture and which of them reconfigures — and, the part that was a
        // crash, *when* — is the model's, so it can be tested without a
        // surface. The harness has none.
        let answer = gfx.surface.as_ref().map(wgpu::Surface::get_current_texture);
        let (acquisition, texture) = match answer {
            // No window to draw into, which is what hidden means.
            None => (swapchain::Acquisition::Occluded, None),
            Some(wgpu::CurrentSurfaceTexture::Success(t)) => {
                (swapchain::Acquisition::Fresh, Some(t))
            }
            Some(wgpu::CurrentSurfaceTexture::Suboptimal(t)) => {
                (swapchain::Acquisition::Suboptimal, Some(t))
            }
            Some(wgpu::CurrentSurfaceTexture::Outdated) => (swapchain::Acquisition::Outdated, None),
            Some(wgpu::CurrentSurfaceTexture::Lost) => (swapchain::Acquisition::Lost, None),
            Some(wgpu::CurrentSurfaceTexture::Occluded) => (swapchain::Acquisition::Occluded, None),
            Some(wgpu::CurrentSurfaceTexture::Timeout) => (swapchain::Acquisition::Timeout, None),
            Some(other) => {
                log::warn!("could not acquire surface texture: {other:?}");
                (swapchain::Acquisition::Failed, None)
            }
        };
        // The one line where wgpu's answer and the model's meet, and therefore
        // the one place they can disagree. Everything `swapchain` proves is
        // about answers it was *shown*: map a texture-carrying acquisition
        // onto `Outdated` here and the Wayland crash comes back with every
        // test in that module still passing, because the plan would not be
        // wrong — this translation would. Debug-only: it is a statement about
        // the two arms above, which cannot change at runtime.
        debug_assert_eq!(
            acquisition.carries_texture(),
            texture.is_some(),
            "{acquisition:?} was translated from an answer that disagrees with it"
        );
        let frame = swapchain::plan(acquisition);
        // A texture this frame is not going to draw into is let go of *before*
        // the surface is touched, and this is the order rather than the
        // reverse: a reconfigure is refused while any acquired texture is
        // alive, whether or not the frame holding it meant to use it.
        let acquired = texture.filter(|_| frame.draws());
        if frame.reconfigure_now() {
            gfx.reconfigure_surface();
        }
        // Where a texture *is* being drawn into, the reconfigure waits for the
        // frame after this one. Doing it here — which is what this code used
        // to do on `Suboptimal` — is the validation error "`SurfaceOutput`
        // must be dropped before a new `Surface` is made", and
        // `crash::device_error` makes that fatal, as it must.
        //
        // No redraw is asked for to carry it out, deliberately. This frame was
        // drawn and is correct — a suboptimal swapchain is the wrong size or
        // scale for the window, not the wrong picture — and asking for a frame
        // whose only purpose is to reconfigure is the shape that burned a
        // fifth of a core before `repaint_at` existed, since a driver that
        // keeps answering `Suboptimal` would keep asking. On the desktop what
        // makes a surface suboptimal is a resize or a scale change, and winit
        // emits `Resized` for both — including on Wayland, where a scale
        // change queues one — which requests a redraw and reconfigures on the
        // spot. Vulkan also reports it for a surface *transform* change, which
        // is a device rotation: no desktop produces one, and on Android, where
        // a phone held sideways is rotated for good, wgpu reads the answer as
        // an ordinary success.
        gfx.reconfigure_pending |= frame.reconfigure_later();

        // The renderer of the document in front. Every other open document has
        // one of its own, holding its pixels, untouched until it is switched to.
        let has_canvas = gfx.canvases.contains_key(&self.editor.session.active_id());
        if !has_canvas {
            log::error!("the active document has no canvas renderer");
        }

        let Some(surface_texture) = acquired.filter(|_| has_canvas) else {
            // Frees are applied even though nothing was drawn, and here — and
            // only here — they may be applied at once: no command buffer was
            // recorded, so nothing can be holding a draw against them. See
            // `submit_frame` for why the ordering matters everywhere else.
            release_finished_textures(&mut gfx.egui_renderer, &textures_delta.free);
            self.editor.perf.skipped();
            if self.editor.perf.running() {
                gfx.window.request_redraw();
            }
            return;
        };
        marks.mark(perf::Phase::Wait, std::time::Instant::now());
        let view = surface_texture
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let mut encoder = gfx
            .gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame"),
            });

        // --- autosave ---
        // Into this frame's own encoder, so a document being read back off the
        // GPU costs one recorded copy rather than a submission of its own. It
        // may be reading a document that is not the one in front: every open
        // document is autosaved, in turn, and a background document's pixels
        // are in its own renderer.
        //
        // `quiet` is what keeps this out of a stroke. Nothing starts while the
        // pointer is doing anything at all — so "every five minutes" is really
        // "at the first quiet moment after five minutes", which is also what a
        // painter would choose.
        // A float counts as busy even with the pointer up. Its pixels are not
        // in any layer yet, so a document autosaved mid-transform would be
        // written without them — and the file would then disagree with the
        // screen, which is the one thing an autosave must not do.
        let quiet = self.editor.interaction == Interaction::Idle
            && !self.editor.stroke.is_active()
            && self.editor.float.is_none()
            && self.editor.touches.is_empty()
            // Nor while the machine is being measured, which it would be in.
            && !self.editor.perf.running();
        crate::autosave::drive(
            &mut self.editor,
            &gfx.gpu,
            &mut gfx.canvases,
            &mut encoder,
            quiet,
        );

        // --- canvas ---
        // Presence was established above, before the surface was acquired, so
        // that a missing renderer is not a frame abandoned with a swapchain
        // image in hand.
        let front = self.editor.session.active_id();
        // Only the document in front is looked at, so only it keeps a picture.
        for (id, behind) in &mut gfx.canvases {
            if *id != front {
                behind.release_picture();
            }
        }
        let Some(canvas) = gfx.canvases.get_mut(&front) else {
            return;
        };
        canvas.begin_frame();
        // The stroke's own snapshot — see `finish_stroke`, which builds the
        // same style from the same field so the two frames of one stroke cannot
        // be drawn by two different pipelines.
        let dab_style = DabStyle {
            per_dab_color: self.editor.stroke_style.per_dab_color,
            build_up: self.editor.stroke.builds_up(),
        };
        if self.editor.stroke.pending_len() > 0 {
            let dabs: Vec<_> = self.editor.stroke.drain_pending().collect();
            canvas.draw_dabs(
                &gfx.gpu.device,
                &gfx.gpu.queue,
                &mut encoder,
                &dabs,
                dab_style,
            );
        }

        // Before the composite, into the same encoder: the preview slice has to
        // hold this frame's position of the picture by the time the stack is
        // drawn. It restores only what the previous frame wrote plus what this
        // one will, and allocates nothing.
        if let Some(float) = self.editor.float.as_ref() {
            canvas.draw_float(
                &gfx.gpu.queue,
                &mut encoder,
                &FloatParams {
                    inverse: float.xf.inverse(),
                    dest: float.xf.dest_rect(self.editor.doc.size),
                },
            );
        }

        // Before the composite and into the same encoder, for the reason the
        // float's preview is: an effect is an ordinary draw pointing at an
        // ordinary slice, so those slices have to hold this frame's picture by
        // the time the stack is drawn. Every stale effect is rebaked from the
        // layer **plus the scratch**, which is what makes a shadow follow the
        // brush; a document with no effects is a comparison and a `Vec` and
        // touches no GPU at all.
        //
        // The active *draw* index has to come back out of this, because effect
        // draws sit between the layers and shift it — hand the composite the
        // plain one and the stroke previews on the wrong layer.
        let baked = {
            let stack = self.editor.effected_draws(canvas.float_preview());
            canvas.bake_effects(
                &gfx.gpu.device,
                &gfx.gpu.queue,
                &mut encoder,
                self.editor.effect_slot_base(),
                &stack,
                EffectFrame {
                    active_index: self.editor.active_draw_index(),
                    stroke: self.editor.stroke_style,
                    stroke_live: self.editor.stroke.is_active(),
                },
            )
        };
        // **The one refusal that arrives on a frame nobody asked for.** A bake
        // promotes every slice it targets and a promotion asks the device for a
        // page, so an out-of-memory reaches this path while somebody is
        // painting — where an open and a layer both follow a command. It is
        // taken rather than read, and the renderer only offers it once per
        // episode, so this cannot become a dialog at the frame rate.
        let effects_refused = canvas.take_effect_refusal();
        let layer_draws = baked.draws;
        let active_draw = baked.active_index;

        // A smudging brush needs to know what it is passing over. The read is
        // asynchronous: this records a sample and collects whichever earlier one
        // has come home, so no frame ever waits on the GPU. The probe is taken
        // *after* this frame's dabs so a brush scrubbed back and forth picks up
        // its own wet paint, and before the screen composite so the two share
        // the encoder.
        if let Some((point, radius)) = self.editor.stroke.probe() {
            canvas.probe_canvas(
                &gfx.gpu.device,
                &gfx.gpu.queue,
                &mut encoder,
                &ProbeParams {
                    layers: &layer_draws,
                    active_index: active_draw,
                    stroke: self.editor.stroke_style,
                    doc_point: point,
                    radius,
                },
            );
        }
        // One layer thumbnail's next pass, into the same encoder. Requested and
        // driven here rather than from the panel because the panel has no
        // encoder and no device; what the panel decides is only *which* slot,
        // and that is `Thumbs::wanted`'s, in a model with no drawing in it.
        //
        // At most one job is in flight at a time, so a document with sixty
        // layers fills its list over a couple of seconds rather than in one
        // frame — which is the right trade for something nobody is waiting on.
        if !plan.live {
            thumbs::request(&mut self.editor, canvas);
        }
        canvas.drive_thumb(&gfx.gpu.device, &mut encoder);

        // What a measurement changes about the canvas, all of it: a camera of
        // its own and a way of drawing, both put down again below.
        canvas.set_screen(match plan.canvas {
            perf::Canvas::Shipped => Screen::Shipped,
            perf::Canvas::Flat => Screen::Flat,
            perf::Canvas::Direct => Screen::Direct,
            perf::Canvas::Redrawn => Screen::Redrawn,
        });
        let camera = plan.view.camera(
            &self.editor.camera,
            self.editor.doc.size.as_vec2(),
            Vec2::new(gfx.config.width as f32, gfx.config.height as f32),
        );
        let backdrop = self.editor.palette().backdrop_display();
        let (middle, half) = (self.editor.canvas_pivot, self.editor.canvas_size * 0.5);
        let page = canvas.prepare_screen(
            &gfx.gpu.device,
            &gfx.gpu.queue,
            &mut encoder,
            &CompositeParams {
                camera: &camera,
                pivot: self.editor.canvas_pivot,
                layers: &layer_draws,
                active_index: active_draw,
                stroke: self.editor.stroke_style,
                backdrop,
                export: false,
                // The one call that is the screen, and therefore the only one
                // that filters. Free at zoom 1 and above, where the footprint
                // is zero and the tap is the one it always was.
                minify: true,
            },
            (middle - half, middle + half),
            UVec2::new(
                surface_texture.texture.width(),
                surface_texture.texture.height(),
            ),
        );

        // --- egui on top ---
        // Tessellated and uploaded above, before the surface was acquired.
        let screen_descriptor = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [gfx.config.width, gfx.config.height],
            pixels_per_point,
        };
        gfx.egui_renderer.update_buffers(
            &gfx.gpu.device,
            &gfx.gpu.queue,
            &mut encoder,
            &paint_jobs,
            &screen_descriptor,
        );
        {
            // The canvas and the interface in one pass: see `prepare_screen`,
            // which is also why the surround is the clear.
            let [r, g, b] = backdrop.map(f64::from);
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("window"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color { r, g, b, a: 1.0 }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime();
            canvas.draw_screen(&mut pass, &page);
            if plan.interface {
                gfx.egui_renderer
                    .render(&mut pass, &paint_jobs, &screen_descriptor);
            }
        }
        canvas.set_screen(Screen::Shipped);
        marks.mark(perf::Phase::Record, std::time::Instant::now());
        // Submit, and only then give egui's finished textures back. The two are
        // one call because they must not be separable — see `submit_frame`.
        submit_frame(
            &gfx.gpu,
            &mut gfx.egui_renderer,
            encoder,
            &textures_delta.free,
        );
        // Started on the frame that first has somebody looking, and put away on
        // the first that has nobody.
        if !self.editor.perf.listening() {
            gfx.gpu_clock = None;
        } else if gfx.gpu_clock.is_none() {
            gfx.gpu_clock = GpuClock::start(&gfx.gpu.device);
        }
        if let Some(clock) = &mut gfx.gpu_clock {
            clock.note(&gfx.gpu.queue, self.editor.perf.frames.next(), marks.last());
        }
        #[cfg(target_os = "android")]
        gfx.pacer.submitted(&gfx.gpu.queue);
        surface_texture.present();
        marks.mark(perf::Phase::Submit, std::time::Instant::now());
        self.editor.perf.end(marks);

        // The probe's copy is only submitted now, so mapping it has to wait
        // until here. Collecting is a non-blocking poll: whatever came home
        // feeds the stroke, and whatever did not is picked up next frame.
        // Gated on the *brush*, not on `dab_style`. The probe exists to tell a
        // smudging stroke what it is passing over, and a coloured stamp is on
        // the same colour path without wanting any of that — sampling the canvas
        // for a stroke that never reads the answer is a readback a frame, in
        // rotation, for nothing.
        if self.editor.stroke.is_coloured()
            && let Some(canvas) = gfx.canvases.get_mut(&self.editor.session.active_id())
        {
            canvas.submit_probes();
            if let Some(sample) = canvas.take_probe(&gfx.gpu.device) {
                self.editor.stroke.absorb(sample);
            }
        }

        // The thumbnail's copy, mapped now that the frame holding it has been
        // submitted, and collected by a poll that never waits — the smudge
        // probe's arrangement exactly, and for the same reason.
        if let Some(canvas) = gfx.canvases.get_mut(&self.editor.session.active_id()) {
            canvas.submit_thumb();
            if let Some(thumb) = canvas.take_thumb(&gfx.gpu.device) {
                self.editor.thumbs.accept(&gfx.egui_ctx, thumb);
                // The list is not otherwise redrawn until something happens,
                // and a thumbnail arriving is something happening.
                gfx.window.request_redraw();
            }
        }

        // Said here rather than beside the bake, because the bake holds the
        // renderer and this writes the editor. Once per episode — see
        // `CanvasRenderer::take_effect_refusal` — and it is the *only* thing on
        // this path that tells the artist their effects are not being drawn.
        if let Some(refused) = effects_refused {
            self.editor.notice = Some(vram::effect_refused(&refused));
        }

        // The autosave's own readback, mapped now that the frame holding its
        // copy has been submitted, and collected by a poll that never waits.
        // Anything the writer thread has finished is applied here too.
        if let Some(notice) =
            crate::autosave::collect(&mut self.editor, &gfx.gpu, &mut gfx.canvases)
        {
            self.editor.notice = Some(notice);
        }

        // An offer raised by the collect above arrived *after* this frame was
        // presented, so nothing on screen holds it — and under
        // `ControlFlow::Wait` a value appearing in a field is not an event.
        // The same wake-up the update check and the autosave's writer need.
        if self.editor.recovery.take_arrived() {
            gfx.window.request_redraw();
        }

        // Keep the frames coming while a stroke is live; otherwise the app
        // goes back to sleep until the next input event. A capture in flight
        // needs the same: under `ControlFlow::Wait` a document being read back
        // would otherwise stop dead the moment the painter took their hand off
        // the mouse, which is exactly when it started.
        // A thumbnail in flight needs the same: it takes several frames, and
        // under `ControlFlow::Wait` a list left half filled in would stay that
        // way until the user moved the mouse.
        if self.editor.interaction == Interaction::Drawing
            || self.editor.perf.running()
            || self.editor.autosave.capturing()
            || gfx
                .canvases
                .get(&self.editor.session.active_id())
                .is_some_and(CanvasRenderer::thumb_in_flight)
        {
            gfx.window.request_redraw();
        }

        // Applied after the `gfx` borrow ends, since these take `&mut self`.

        // A float only ever exists with the transform tool in hand and on the
        // layer it was picked up from. Checked here, once, rather than at every
        // control that can change either: the rail, the Window menu's
        // shortcuts, the layer list and a preset all reach one of them, and an
        // invariant enforced at five call sites is one that will be forgotten
        // at the sixth. The preview would otherwise go on standing in front of
        // a layer nobody is editing.
        if let Some(float) = self.editor.float.as_ref()
            && (self.editor.ui.tool != Tool::Transform
                || self.editor.layers.active_slot() != Some(float.slot))
        {
            self.finish_transform();
        }

        if actions.undo {
            self.undo_command();
        }
        if actions.redo {
            self.redo_command();
        }
        if let Some(axis) = actions.flip_canvas {
            self.flip_canvas(axis);
        }
        if let Some(position) = actions.history_jump {
            self.jump_history(position);
        }
        if actions.clear {
            self.clear_active_layer();
        }
        // The selection's own strip of controls. The GPU is what a copy and a
        // cut need, so like every other entry here they come back as a request
        // rather than being carried out where they were drawn.
        if actions.copy_selection {
            self.copy_selection();
        }
        if actions.cut_selection {
            self.cut_selection();
        }
        if actions.paste {
            self.paste();
        }
        if let Some(role) = actions.path_from_selection {
            self.path_from_selection(role);
        }
        if std::mem::take(&mut self.editor.trace_requested) {
            self.trace_outline();
        }
        self.spend_cutter_request();
        if actions.new_vector_layer {
            self.add_vector_layer();
        }
        if actions.open_export {
            self.editor.export_form.open = true;
        }
        if let Some(options) = actions.export {
            self.export(options);
        }
        if actions.export_print_sheet {
            self.export_print_sheet();
        }
        if let Some(command) = self.queued_file_command.take() {
            self.file_command(command);
        }
        if actions.save {
            self.save_document(false);
        }
        if actions.save_as {
            self.save_document(true);
        }
        if let Some(index) = actions.save_and_close {
            // The prompt is always raised on the document in front, but the
            // pairing is made explicit here: saving one tab and closing another
            // would lose work in the most confusing way available. A switch to
            // the tab that is already active costs nothing.
            self.switch_document(index);
            // Closed only on a written file. A cancelled dialog or a failed
            // write leaves the tab open, still holding what it was about to
            // lose.
            if self.save_document(false) {
                self.close_document(index);
            }
        }
        if let Some(index) = actions.use_tip_and_close {
            // Paired for the reason `save_and_close` is: the prompt can be
            // raised on a tab that is not in front, and taking one canvas as a
            // stamp while closing another would lose the work in the most
            // confusing way available.
            self.switch_document(index);
            // Closed only if the stamp was actually taken. A canvas nobody has
            // painted on is refused, and the tab stays open holding it.
            if self.commit_tip() {
                self.close_document(index);
            }
        }
        // **Before the click, not after**, and the order is the one the Colour
        // panel's settings keep: a switch moved this frame has to be in force by
        // the time the button beside it is acted on, or the artist's first press
        // after flipping it does the opposite of what the switch says. Both were
        // drawn from the same frame's readings, so the click cannot be one the
        // new setting would have refused — `place_state` was computed before the
        // toggle and `add_text_layer` gates for real either way.
        if let Some(own) = actions.text_own_layer {
            self.editor.ui.text_own_layer = own;
            crate::prefs::mark_dirty();
        }
        if actions.place_text {
            self.place_text();
        }
        if actions.take_text_colour {
            // One writer per frame, as the layer ticks are: the panel is drawn
            // from `Editor::text_colour` read before this line, so a change
            // landing half way through would leave the preview and the button
            // disagreeing about what Update will paint.
            let colour = self.editor.color;
            if let Some(editing) = self.editor.text.editing.as_mut() {
                editing.colour = colour;
            }
        }
        if actions.update_text {
            self.update_text_layer();
        }
        if actions.convert_text_to_paint {
            self.convert_text_to_paint();
        }
        if actions.group_layers {
            self.group_layers();
        }
        if actions.add_layer {
            self.add_layer();
        }
        if actions.add_mask {
            self.add_mask();
        }
        if actions.remove_mask {
            self.remove_mask();
        }
        if let Some(index) = actions.delete_layer {
            self.delete_layer(index);
        }
        if actions.delete_picked {
            self.delete_picked_layers();
        }
        if let Some(index) = actions.move_layer_up {
            self.record_move(|layers| layers.move_up(index).is_some());
        }
        if let Some(index) = actions.move_layer_down {
            self.record_move(|layers| layers.move_down(index).is_some());
        }
        // The Layers panel's drag, through the same gate the chevrons use so a
        // float is put down first whichever control asked. `reorder_to` judges
        // the move again, so a drop the panel accepted a frame ago against a
        // stack the settling has since changed is refused rather than obeyed —
        // and a refusal records nothing at all.
        if let Some((from, to, depth)) = actions.reorder_layer {
            self.record_move(|layers| layers.reorder_to(from, to, depth));
        }
        if actions.fit_view {
            self.editor.fit_view();
        }
        if actions.reset_zoom {
            self.editor.camera.zoom = 1.0;
        }
        if actions.zoom_in {
            self.editor.zoom_by(ZOOM_KEY_STEP);
        }
        if actions.zoom_out {
            self.editor.zoom_by(1.0 / ZOOM_KEY_STEP);
        }
        if actions.turn_left {
            self.editor.turn_by(-TURN_STEP);
        }
        if actions.turn_right {
            self.editor.turn_by(TURN_STEP);
        }
        if actions.reset_turn {
            self.editor.reset_turn();
        }
        if let Some(index) = actions.pick_tab {
            self.switch_document(index);
        }
        if actions.new_document {
            self.new_document();
        }
        if let Some(doc) = actions.create_document {
            self.create_document(doc);
        }
        if actions.new_tip {
            self.new_tip_document();
        }
        if actions.commit_tip {
            self.commit_tip();
        }
        if let Some(change) = actions.canvas_change {
            self.apply_canvas(change);
        }
        if actions.open_file {
            self.open_file();
        }
        if let Some(index) = actions.close_tab {
            self.close_document(index);
        }
        if actions.reveal_autosaves
            && let Some(dir) = crate::autosave::internal_dir()
            && let Err(e) = crate::autosave::reveal(&dir)
        {
            // Logged rather than shown: the settings dialog prints the path
            // beside the button, so somebody whose desktop has no file manager
            // still has what they need.
            log::warn!("could not open {}: {e}", dir.display());
        }
        // Before the dismissal, so a frame in which both were somehow set still
        // opens what was asked for before the offer is put away.
        if actions.recover {
            self.recover_documents();
        }
        if actions.dismiss_recovery {
            self.dismiss_recovery();
        }
        if actions.save_all_and_quit {
            self.editor.ui.quit_prompt = false;
            // Quits only if every document was actually written. A cancelled
            // file dialog on the third of four is not permission to discard the
            // other three — the same reading of "Save" the close prompt takes.
            self.editor.quit_requested = self.save_every_document();
            if !self.editor.quit_requested {
                self.editor.ui.quit_prompt = true;
            }
        }
        if actions.quit {
            self.editor.ui.quit_prompt = false;
            self.editor.quit_requested = true;
        }

        // Last, and after the interface has run at least once: the preferences
        // file is read by `settings::show`, so this is the first point at which
        // "does the user want this check?" has an answer. Returns immediately
        // on every frame but one.
        self.editor.updates.start_if_due();
    }

    // --- documents -------------------------------------------------------

    /// Show another open document.
    ///
    /// The state swap is the editor's; all that happens here is that a stroke
    /// still in flight is finished into the document it was started on, before
    /// that document stops being the one the renderer writes to.
    fn switch_document(&mut self, index: usize) {
        if index == self.editor.session.active_index() {
            return;
        }
        self.finish_transform();
        self.finish_stroke();
        if self.editor.switch_tab(index) {
            self.request_redraw();
        }
    }

    fn new_document(&mut self) {
        let doc = self.editor.doc;
        self.create_document(doc);
    }

    /// Open a blank document with the settings the New dialog was given.
    fn create_document(&mut self, doc: Document) {
        self.finish_transform();
        self.finish_stroke();
        let id = self.editor.create_document(doc);
        let slots = self.editor.layers.slot_capacity_needed();
        if let Some(gfx) = self.gfx.as_mut() {
            gfx.add_canvas(id, &doc, slots);
        }
        self.request_redraw();
    }

    /// Open a canvas to draw the brush in hand's bitmap tip on.
    ///
    /// What the canvas *is* — square, 256 pixels, transparent — is
    /// `umber_core::tip::authoring_document`'s, with the argument for each half
    /// beside it. Nothing about the shape of it is decided here.
    ///
    /// An ordinary document in every other respect: it has an undo history, it
    /// can be saved as a picture, and closing it unsaved asks the same question
    /// every other tab asks. Only the tab's [`Tab::tip_for`] says otherwise,
    /// which is what the strip along the top and "Use as tip" read.
    ///
    /// [`Tab::tip_for`]: crate::session::Tab::tip_for
    fn new_tip_document(&mut self) {
        let Some(preset) = self
            .editor
            .active_preset
            .and_then(|i| self.editor.presets.get(i))
        else {
            return;
        };
        let target = umber_core::TipTarget::new(&preset.id, &preset.name);
        let doc = umber_core::tip::authoring_document();

        self.finish_transform();
        self.finish_stroke();
        let id =
            self.editor
                .open_document(DocumentState::blank(doc), target.title(), None, Vec::new());
        let tab = self.editor.session.active_tab_mut();
        tab.tip_for = Some(target);
        let slots = self.editor.layers.slot_capacity_needed();
        if let Some(gfx) = self.gfx.as_mut() {
            gfx.add_canvas(id, &doc, slots);
        }
        // The brush editor is a modal over the canvas the artist has just been
        // sent to; leaving it up would hide the thing they are meant to paint.
        self.editor.ui.brush_editor_open = false;
        self.request_redraw();
    }

    /// Turn the tip canvas in front into the stamp it was opened for.
    ///
    /// The pixels come off `export_rgba` — the *screen* composite pass with an
    /// export flag, which is the same one the PNG export, the eyedropper and
    /// the autosave use, so what is stamped is byte for byte what the artist
    /// was looking at. There is deliberately no second flattener here.
    ///
    /// It answers with straight-alpha sRGB, and the alpha is the whole of what
    /// is taken: `TipMask::from_alpha` has the argument, and the short version
    /// is that a tip document starts transparent, so its alpha *is* the paint
    /// laid on it. Colour is discarded because a tip has none — the palette
    /// decides that at painting time.
    ///
    /// Where the mask *goes* is `brushlib::commit_tip`'s, including both ways
    /// it can fail to reach the brush it was drawn for.
    /// Answers whether the canvas was taken. `false` means the stamp is still
    /// only on the canvas — nothing was painted, the mask was refused, or the
    /// document has no renderer — which is what stops the close prompt closing
    /// a tab that still holds the only copy of the work.
    fn commit_tip(&mut self) -> bool {
        self.finish_transform();
        self.finish_stroke();
        let Some(target) = self.editor.session.active_tab().tip_for.clone() else {
            return false;
        };
        let id = self.editor.session.active_id();
        // Effects included: a tip is what the artist painted, and a shadow they
        // dialled is part of that. `App::baked_draws` before the scope, because it
        // wants `&mut self`.
        let Some(layers) = self.baked_draws(None) else {
            return false;
        };
        // Scoped so the borrow of `self.gfx` ends before the editor is taken
        // mutably below. The context is an `Arc` inside, so cloning it is a
        // refcount rather than a copy of egui's state.
        let Some((ctx, pixels)) = ({
            let gfx = self.gfx.as_ref();
            gfx.and_then(|gfx| gfx.canvases.get(&id).map(|canvas| (gfx, canvas)))
                .map(|(gfx, canvas)| {
                    (
                        gfx.egui_ctx.clone(),
                        canvas.export_rgba(&gfx.gpu.device, &gfx.gpu.queue, &layers),
                    )
                })
        }) else {
            return false;
        };

        let size = self.editor.doc.size;
        let mask = match umber_core::TipMask::from_alpha(size.x, size.y, &pixels) {
            Ok(mask) => mask,
            Err(error) => {
                self.editor.notice = Some(Notice {
                    title: "That canvas cannot be a brush tip".to_string(),
                    lines: vec![error.to_string()],
                });
                return false;
            }
        };
        // A canvas nobody has painted on is not a brush. Caught here rather
        // than at the library, because the honest answer is "there is nothing
        // on it yet" rather than a file error — and because a mask of all
        // zeroes would be a brush that silently paints nothing.
        if mask.coverage().iter().all(|&coverage| coverage == 0) {
            self.editor.notice = Some(Notice {
                title: "There is nothing on this canvas yet".to_string(),
                lines: vec![
                    "Paint the stamp first. What you paint becomes coverage: colour is \
                     ignored and opacity is the strength."
                        .to_string(),
                ],
            });
            return false;
        }

        let outcome = crate::brushlib::commit_tip(&ctx, &mut self.editor, &target, mask);
        // Raised as a dialog rather than left in the brush library's own notice
        // strip, because the Brushes panel can be closed — and this one writes
        // to the user's library, so it has to be seen whatever the layout is
        // doing. It is one dialog per deliberate press, not a recurring one.
        self.editor.notice = Some(Notice {
            title: outcome.title,
            lines: vec![outcome.detail],
        });
        self.request_redraw();
        true
    }

    /// Apply the Canvas settings dialog's answer to the document in front.
    ///
    /// The stroke is finished first: a resize throws the scratch surface away,
    /// so a stroke still in flight would be lost rather than committed. Then
    /// the editor takes the new document — which is also what clears the undo
    /// history when the geometry moves — and the GPU carries the pixels across.
    fn apply_canvas(&mut self, change: canvasdlg::CanvasChange) {
        // Before the stroke, because a resize throws the float's storage away
        // too — and its rectangles name pixels of a canvas that is about to
        // stop existing.
        self.finish_transform();
        self.finish_stroke();
        let id = self.editor.session.active_id();
        // A resize throws the layer textures away and rebuilds them, so a
        // capture part-way through would assemble a file out of layers of two
        // different sizes. `CanvasRenderer::resize` cancels its own half; this
        // is the scheduler's.
        self.stop_autosave_of(id);
        let doc = change.doc;
        // Refused before anything moves, and the dialog's Apply is disabled
        // to match, so this catches only what the dialog could not see.
        if self.editor.resize_refused(doc.size) {
            self.editor.notice = Some(resize_refusal_notice());
            return;
        }
        let resized = self.editor.apply_canvas(doc, change.anchor);
        // What the new array has to hold. Read *after* `apply_canvas`, which is
        // what drops the selection and clears the history — neither of which
        // moves a claim, but the number has to be the one the stack ends the
        // command with rather than the one it started it with.
        //
        // A resize used to rebuild at the old canvas's slice count, so a 512²
        // document holding 256 slices came back as 102.4 GB at 10000². See
        // `CanvasRenderer::resize`; the float is already down (`finish_transform`
        // above) and the renderer gives its effect slices back itself, so this
        // figure really is the whole of what the array must carry.
        let live = self.editor.layers.slot_capacity_needed();

        if let Some(gfx) = self.gfx.as_mut()
            && let Some(canvas) = gfx.canvases.get_mut(&id)
        {
            if resized {
                canvas.resize(
                    &gfx.gpu.device,
                    &gfx.gpu.queue,
                    doc.size,
                    change.anchor,
                    live,
                );
            }
            canvas.set_background(doc.background);
        }
        self.request_redraw();
    }

    /// Close a document and free the GPU storage that was holding its pixels.
    fn close_document(&mut self, index: usize) {
        self.finish_transform();
        self.finish_stroke();
        self.editor.ui.close_prompt = None;
        // Before the tab goes: the renderer is about to be dropped, and the
        // scheduler would otherwise wait for ever for a document that no longer
        // exists — which would stop every *other* document being autosaved,
        // since only one capture runs at a time.
        if let Some(id) = self.editor.session.tabs().get(index).map(|t| t.id) {
            self.stop_autosave_of(id);
        }
        let Some(closed) = self.editor.close_tab(index) else {
            return;
        };
        if let Some(gfx) = self.gfx.as_mut() {
            // Dropping the renderer releases the layer texture array — several
            // megabytes per document, which is the whole reason closing a tab
            // has to reach the GPU at all.
            gfx.canvases.remove(&closed);
        }
        self.request_redraw();
    }

    /// Open a document written by another application.
    fn open_file(&mut self) {
        let extensions = umber_core::docimport::supported_extensions();
        self.save_before_picker();
        let Some(path) = crate::filedialog::FileDialog::new()
            .set_title("Open document")
            // Built from the importer's own list rather than typed out again,
            // so a format added there appears here without a second edit.
            .add_filter("Paintable documents", extensions)
            .add_filter("All files", &["*"])
            .pick_file()
        else {
            return;
        };
        self.open_path(&path);
    }

    fn open_path(&mut self, path: &Path) {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.display().to_string());
        self.begin_open(path, name, Some(path.to_path_buf()), false);
    }

    /// Open `source` as a document, presenting it as `title` and remembering
    /// `record_path` as the file it belongs to.
    ///
    /// Those two are the same file for everything but a **recovered autosave
    /// copy**, and there they must not be: the pixels come out of the internal
    /// copy while the tab has to point at the file the painter chose, or Save
    /// would write into Umber's own autosave folder — somewhere they would
    /// never think to look for their painting, and somewhere the expiry sweep
    /// is the only thing that reads.
    ///
    /// `modified` puts the dot on the tab, which a recovery needs and an
    /// ordinary open does not: the pixels on screen are not what is at
    /// `record_path`, so closing without saving would lose the difference.
    ///
    /// Returns whether a document was actually opened.
    fn open_import(
        &mut self,
        source: &Path,
        name: String,
        record_path: Option<PathBuf>,
        modified: bool,
    ) -> bool {
        // The document in front is about to be parked, and a float belongs to
        // it — its preview lives in *that* document's renderer, which would go
        // on standing in front of a layer when the tab came back.
        self.finish_transform();
        self.finish_stroke();

        let imported = match umber_core::docimport::import(source) {
            Ok(doc) => doc,
            Err(error) => {
                // `ImportError` displays as a finished sentence written for the
                // user; showing it verbatim beats inventing a second wording.
                log::warn!("could not open {}: {error}", source.display());
                self.editor.notice = Some(Notice {
                    title: format!("Could not open “{name}”"),
                    lines: vec![error.to_string()],
                });
                return false;
            }
        };
        self.install_import(imported, name, record_path, modified)
    }

    /// Start reading `source` on a worker, and put a bar on screen.
    ///
    /// **The route every interactive open takes**, because the blocking one
    /// froze the application for 13.4 seconds on a real document — see
    /// `loading.rs` for the measurement. [`Self::open_import`] is still there
    /// and still blocking, for the callers that are not a person waiting: the
    /// autosave's own recovery reads a copy Umber wrote, and the tests want an
    /// answer rather than a frame.
    ///
    /// A second request while one is in flight is refused rather than queued.
    /// Two decodes at once is two documents arriving in an order nobody chose,
    /// and the dialog is modal, so it cannot happen from the interface — what
    /// this catches is the command line and a file dropped on the window.
    fn begin_open(
        &mut self,
        source: &Path,
        name: String,
        record_path: Option<PathBuf>,
        modified: bool,
    ) {
        if self.editor.loading.is_some() {
            log::warn!("already opening a document; ignoring {}", source.display());
            return;
        }
        // The document in front is about to be parked, and a float belongs to
        // it. Done here rather than when the worker answers, so the canvas is
        // settled before anything else can touch it.
        self.finish_transform();
        self.finish_stroke();

        self.editor.loading = Some(loading::Loading::start(
            source.to_path_buf(),
            name,
            record_path,
            modified,
            self.proxy.clone(),
        ));
        self.request_redraw();
    }

    /// Collect a finished decode, if there is one.
    ///
    /// Called once per frame from [`Self::render`]. The GPU half runs here, on
    /// the drawing thread, because only this thread has the device — and it is
    /// free, being the 0 ms end of the measurement. Everything else, including
    /// both ways a decode can end with no document, is
    /// [`loading::collect`]'s, so it can be driven without a window.
    fn collect_loading(&mut self) {
        let Some(collected) = loading::collect(&mut self.editor) else {
            return;
        };
        match collected {
            loading::Collected::Opened(imported, load) => {
                self.install_import(*imported, load.name, load.record_path, load.modified);
            }
            // The dialog is already down and the notice already up.
            loading::Collected::Refused => {}
        }
        self.request_redraw();
    }

    /// Everything that happens once a document has been decoded.
    ///
    /// Split out of [`Self::open_import`] so the blocking path and the threaded
    /// one cannot drift: a document that arrived on a worker is installed by
    /// the same code as one that arrived in line, which is what stops the
    /// device-limit check, the warnings and the tab bookkeeping being written
    /// twice.
    fn install_import(
        &mut self,
        imported: umber_core::docimport::ImportedDocument,
        name: String,
        record_path: Option<PathBuf>,
        modified: bool,
    ) -> bool {
        // The importer bounds itself at 16384 px, but the device is the
        // authority — and it is asked before any of this becomes a document,
        // so a refusal leaves the session exactly as it was.
        if let Some(gfx) = self.gfx.as_ref() {
            let max = gfx.gpu.device.limits().max_texture_dimension_2d;
            if imported.size.x > max || imported.size.y > max {
                self.editor.notice = Some(Notice {
                    title: format!("Could not open “{name}”"),
                    lines: vec![format!(
                        "The canvas is {} × {}, and this GPU cannot hold a texture \
                         larger than {max} pixels on a side.",
                        imported.size.x, imported.size.y,
                    )],
                });
                return false;
            }
        }

        let format = imported.format.label();
        let notes = tabs::summarise(&imported.warnings);
        let umber_core::docimport::Opened {
            document: doc,
            stack: layers,
            uploads,
            // Empty unless the file carried one that resolved against the stack
            // above, and the two are built together for that reason: the
            // patches name stack positions in the file and texture slots here,
            // and the slots do not exist until the stack does.
            history,
        } = imported.open();
        let size = doc.size;
        // **The reservation is stated in pages, computed from the residency
        // about to be uploaded.** It used to be `slot_capacity_needed()` — one
        // canvas-sized slice a layer — and that figure is what refused the
        // artist's 20000×5000 document at 21.2 GB while it held 1.42 GB of
        // paint. A slot costs no storage now, so what has to exist is enough
        // pages for the tiles the pieces reach; `Opened::uploads` already *is*
        // the piece set, which for a `.clip` is block presence.
        //
        // Presence over-reports residency — measured at 1.13× across the
        // corpus and 1.58× on the worst document — so this is an upper bound on
        // what will actually be backed rather than an estimate, which is the
        // right direction for a reservation.
        let grid = umber_core::tile::Grid::new(UVec2::new(size.x, size.y));
        let mut tiles = 0usize;
        for upload in &uploads {
            let mut seen: Vec<(u32, u32)> = upload
                .pieces
                .iter()
                .flat_map(|p| grid.tiles_over(p.rect))
                .collect();
            seen.sort_unstable();
            seen.dedup();
            tiles += seen.len();
        }
        let pages = (tiles as u32).div_ceil(grid.tiles_per_page().max(1));

        // **The layer array is asked for before `open_document`**, which is the
        // whole of how a card that cannot hold it produces a sentence rather
        // than the crash box. `create_texture` failing is an uncaptured device
        // error and `crash::device_error` panics on purpose, so until this
        // existed a document merely too large for the machine was reported as a
        // crash — with the tab already on the strip and the stack already in the
        // editor. Here nothing has touched the *session*, so a refusal leaves it
        // exactly as it was, exactly as the device-limit check above does.
        //
        // Not before `imported.open()`, which has already run: the page count
        // is derived from the pieces that call produced, so there is nothing to
        // ask the device for until they exist. That call has therefore already
        // built this document's host-side buffers, and a refusal here frees
        // them rather than never allocating them.
        //
        // **It does not cover the uploads below.** Those go through
        // `Queue::write_texture`, whose staging buffer is allocated by wgpu's
        // *fatal* error path — an out-of-memory there loses the device before
        // any error scope sees it. `CanvasRenderer::write_layer_rect`'s banding
        // and the submit in the loop bound how much staging can stand at once;
        // they do not make it reportable. See `vram`'s module docs.
        let reserved = match self.gfx.as_ref() {
            Some(gfx) => match gfx.make_canvas(UVec2::new(size.x, size.y), pages) {
                Ok(canvas) => Some(canvas),
                Err(refused) => {
                    // The artist's own count, not the slice count: a masked
                    // layer is two slices and the layers panel would show one.
                    let count = layers.layers().iter().filter(|l| !l.is_folder()).count();
                    self.editor.notice = Some(vram::open_refused(&name, count, &refused));
                    return false;
                }
            },
            None => None,
        };

        let id = self.editor.open_document(
            DocumentState {
                camera: umber_core::Camera::fit(doc.size_vec2(), self.editor.canvas_size),
                doc,
                layers,
                history,
                // Nothing in any format Umber reads carries one, and a
                // selection invented at import would be a claim about the
                // artist's intent that the file did not make.
                selection: None,
                // A document just opened is a document being looked at, not one
                // whose masks are being edited — whatever the last document was.
                edit_target: umber_core::EditTarget::Layer,
            },
            name.clone(),
            record_path,
            notes.clone(),
        );

        if let (Some(gfx), Some(mut canvas)) = (self.gfx.as_mut(), reserved) {
            // The background belongs to this document rather than to whichever
            // one the pipelines were cloned out of — `make_canvas` does not take
            // a `Document`, so this is where the two are paired.
            canvas.set_background(doc.background);
            gfx.install_canvas(id, canvas);
            if let Some(canvas) = gfx.canvases.get_mut(&id) {
                // Each of these submits, and waits per band where the slice is
                // larger than one staging buffer. Nothing in or after this loop
                // used to submit at all, and `Queue::write_texture` keeps its
                // staging until something does, so an N-layer document held N
                // canvas-sized staging buffers on top of the N slices it was
                // filling.
                //
                // **This bounds the loop, it does not empty it.** A submit hands
                // the staging to that submission's fence rather than freeing it,
                // and the unbanded path does not wait — so layers small enough
                // to fit one buffer each can still stand together until the GPU
                // catches up. What is gone is the unbounded case. See
                // `CanvasRenderer::write_layer_rect`, which says the same thing
                // about any loop of it and not only about this one.
                //
                // **A piece at a time, and the rectangle is the reader's.** It
                // used to be one canvas-sized write per layer, which is what
                // made every reader densify what it had read. Whatever no piece
                // covers is left as `install_canvas`'s clear — that is
                // `docimport::PixelPiece`'s rule 3, and it is why there is no
                // "this layer is finished" call here.
                // **Which slices are masks has to be said, before they are
                // written.** A rectangle of bytes does not say what it is for,
                // and what a slot's *absent* tiles read as depends on it: a mask
                // reveals where nothing is stored and a layer is transparent
                // there. An imported mask arrives fully backed, so nothing shows
                // today — until a grow-resize adds a region no copy fills. See
                // `CanvasRenderer::mark_mask_slot`.
                for slot in self.editor.layers.layers().iter().filter_map(|l| l.mask()) {
                    canvas.mark_mask_slot(slot);
                }
                for upload in &uploads {
                    for piece in &upload.pieces {
                        canvas.write_layer_rect(
                            &gfx.gpu.device,
                            &gfx.gpu.queue,
                            upload.slot,
                            piece.rect,
                            &piece.bytes,
                        );
                    }
                }
            }
        }

        log::info!(
            "opened “{name}” as {format}, {} × {}, {} layer(s)",
            size.x,
            size.y,
            uploads.len(),
        );

        // Losses are reported, never left in the log: a painter who opens a
        // Photoshop file and finds it flattened deserves to be told why.
        if !notes.is_empty() {
            self.editor.notice = Some(Notice {
                title: format!("“{name}” opened with changes"),
                lines: notes,
            });
        }
        // A recovered copy is not what is at the path the tab now names, so the
        // dot goes on and closing the tab asks — the same reading of `modified`
        // every other path here takes. After `open_document`, because that is
        // what made this tab the active one.
        if modified {
            self.editor.mark_modified();
            // And that the file this tab names is one nobody has saved to. The
            // autosave writes the internal copy either way and leaves the
            // painter's own file alone until they choose it — see
            // `session::Tab::recovered`.
            self.editor.session.mark_recovered();
        }
        self.request_redraw();
        true
    }

    /// Open the autosave copies the recovery offer was asked for.
    ///
    /// Each becomes an ordinary document wearing the identity it had before the
    /// crash — its own title, and its own file if it had one — so a Save writes
    /// where the painter would expect and never into Umber's autosave folder.
    /// **The copy itself is left exactly where it is.** Recovering is a read;
    /// only `autosave::Reaper` ever removes one, on its own schedule.
    fn recover_documents(&mut self) {
        for (row, entry) in self.editor.recovery.take_wanted() {
            log::info!("recovering “{}” from {}", entry.title, entry.copy.display());
            // The row is marked only on success. A copy that will not open —
            // a truncated archive, a canvas this GPU cannot hold — raises a
            // notice of its own, and the button that would let somebody try
            // again has to still be under it rather than replaced by the word
            // "Opened" beside a document that is not there.
            if self.open_import(&entry.copy, entry.title, entry.original, true) {
                // The document it came out of *is* its copy. Without this the
                // marker would describe it as having none until its first
                // autosave, and a never-saved one would then be written to a
                // second file beside the one it was recovered from.
                let id = self.editor.session.active_id();
                self.editor.autosave.adopt_copy(id, entry.copy);
                self.editor.recovery.note_opened(row);
            }
        }
    }

    /// The recovery offer has been answered, one way or the other.
    ///
    /// Forgets the markers it came from so the same offer is not made on every
    /// start for ever. Nothing else is removed: the copies are documents, and
    /// the one thing in Umber that may delete one of those is `Reaper`.
    fn dismiss_recovery(&mut self) {
        let marks = self.editor.recovery.dismiss();
        self.editor.autosave.forget_marks(&marks);
    }

    // --- the pointer, whichever kind it is ---
    //
    // A mouse reaches winit as `CursorMoved` and `MouseInput`; a pen on Windows
    // Ink reaches it as `WindowEvent::Touch` and produces neither. The three
    // functions below are what both families call, so a gesture is decided in
    // one place and a tablet cannot be left behind by a change made for a
    // mouse. What each family still owns is only what it alone can know: which
    // button, which contact id, and what the device reported for pressure.

    /// A press landed on the canvas. Returns what it was taken to mean, which
    /// is what the touch path uses to decide whether this contact owns the
    /// gesture that follows.
    ///
    /// `reported` is the device's pressure where there is one — a mouse has
    /// none and passes `None`.
    fn pointer_pressed(
        &mut self,
        pos: Vec2,
        reported: Option<f32>,
        pointer: gesture::Pointer,
    ) -> gesture::Press {
        let decision = gesture::press(pointer);
        // Observation only, and the *resolved* answer rather than a second run
        // of the decision — the same rule `note_resolved` lives by. See
        // `inputlog`.
        self.editor.input.note_gesture(decision);

        // A press that begins something *else* ends the stroke that is running,
        // and it has to happen here rather than at the call sites: a pan takes
        // `Interaction` over, and `pointer_released` dispatches on
        // `Interaction`, so the button that was drawing comes up and never
        // reaches `finish_stroke` at all. Finish rather than cancel, and not
        // what `Contact::Pinch` does — `gesture::supersedes_stroke` has the
        // whole argument and both failure modes.
        if gesture::supersedes_stroke(decision) && self.editor.stroke.is_active() {
            self.finish_stroke();
        }
        // And a press the Path tool is holding, for the same reason: a middle
        // press taking `Interaction` over as a pan means the release the tool
        // is waiting for is dispatched as the pan's. A Path press is the tool's
        // own and replaces its hold itself.
        if decision != gesture::Press::Path {
            self.editor.interrupt_path_gesture();
        }

        // Every press ends the brush-size drag except the one that is carrying
        // it on. A mouse press is never a contact, so without "press to
        // resize" `press` can never answer `ResizeBrush` for one and this
        // stays exactly the rule it always was: Alt with a button is the
        // eyedropper, Alt without one is the resize, and a press is what tells
        // them apart. With that preference on a button carries the drag as a
        // contact does, and the release settles tap-or-drag for both.
        if decision != gesture::Press::ResizeBrush {
            self.set_brush_resize(false);
        }
        if decision == gesture::Press::Ignored {
            return decision;
        }
        // A touch carries its own position and `Editor::cursor` does not follow
        // it, so this is where a pen's press puts it. For a mouse it is what
        // `CursorMoved` already left there.
        self.editor.cursor = pos;
        self.editor.last_cursor = pos;

        match decision {
            gesture::Press::Ignored => {}
            // The model decides whether this press anchors the drag or merely
            // carries on the one Alt put down; either way the release reads
            // `pressed` to settle tap-or-drag.
            gesture::Press::ResizeBrush => {
                let size = self.editor.brush.size;
                let zoom = self.editor.camera.zoom;
                if let Some(resize) = &mut self.editor.brush_resize {
                    resize.press(pos, size, zoom);
                }
            }
            gesture::Press::Pan => self.editor.interaction = Interaction::Panning,
            gesture::Press::Zoom => {
                self.editor.zoom_anchor = pos;
                self.editor.interaction = Interaction::Zooming;
            }
            gesture::Press::Rotate => {
                self.editor.turn_grip = umber_core::viewturn::Grip::default();
                self.editor.interaction = Interaction::Rotating;
            }
            gesture::Press::Paint => {
                let point = self.editor.sample(pos, reported);
                self.start_stroke(point);
            }
            gesture::Press::Select => {
                let doc = self.editor.screen_to_doc(pos);
                // The same op the mouse path takes. A pen user holding Shift
                // means to add to the selection just as a mouse user does.
                let op = self.selection_op();
                self.editor.selection_press(doc, op);
            }
            gesture::Press::Transform => self.transform_press(pos),
            gesture::Press::Path => {
                let doc = self.editor.screen_to_doc(pos);
                // Ctrl borrows Edit for this one gesture. Read here, where both
                // pointers arrive, so a pen with a keyboard beside it has it as
                // a mouse does; Cmd is accepted for the reason `selection_op`
                // gives.
                let ctrl = self.modifiers.control_key() || self.modifiers.super_key();
                self.editor.interaction = Interaction::Pathing;
                self.editor.path_press(doc, ctrl);
            }
            gesture::Press::Eyedropper => {
                // A *drag*, not a click, and that is the whole of how a colour
                // outside the window is reachable: winit keeps the mouse
                // capture for as long as a button is held, so the moves go on
                // arriving once the pointer has left. `syspick`'s module docs
                // have it.
                self.editor.interaction = Interaction::Picking;
                // Once here as well as on the frame, so that a press and a
                // release inside one frame still takes the colour it landed
                // on — which is what an Alt-click has always done and is most
                // of how this gesture is used. `pick_now` records where, so
                // the frame does not immediately pay a second read for the
                // same pixel.
                self.pick_now();
            }
        }
        decision
    }

    /// The pointer moved. Returns whether the frame is worth asking for.
    fn pointer_moved(&mut self, pos: Vec2, reported: Option<f32>) -> bool {
        self.editor.last_cursor = self.editor.cursor;
        self.editor.cursor = pos;
        let pivot = self.editor.canvas_pivot;
        let mut dragging_float = false;
        let mut rubber_band = false;

        match self.editor.interaction {
            Interaction::Drawing => {
                let point = self.editor.sample(pos, reported);
                self.editor.stroke.extend(point);
            }
            Interaction::Selecting => {
                let doc = self.editor.screen_to_doc(pos);
                self.editor.selection_moved(doc);
            }
            Interaction::Pathing => {
                let doc = self.editor.screen_to_doc(pos);
                self.editor.path_moved(doc, self.modifiers.shift_key());
            }
            // Nothing to do but ask for a frame, which the return below does:
            // the sample itself is taken once per *frame* rather than once per
            // event, because a read of the desktop costs a display refresh and
            // a read of the canvas blocks on the GPU. `Self::picked_at` has the
            // measurement. `Editor::cursor` was written just above, so the
            // frame already knows where to look.
            Interaction::Picking => {}
            Interaction::Panning => {
                let delta = pos - self.editor.last_cursor;
                self.editor.camera.pan_by_screen(delta);
            }
            Interaction::Zooming => {
                // Zooms about where the drag started, which is the convention
                // every other paint app uses. Right and up zoom in; how the two
                // axes combine into one factor is `Camera::zoom_drag_factor`'s,
                // so it can be reasoned about and tested without a pointer.
                let delta = pos - self.editor.last_cursor;
                let factor = umber_core::Camera::zoom_drag_factor(delta);
                let anchor = self.editor.zoom_anchor;
                self.editor.camera.zoom_at(anchor, factor, pivot);
            }
            Interaction::Rotating => {
                let from = self.editor.last_cursor;
                umber_core::viewturn::turn_by_drag(
                    &mut self.editor.turn_grip,
                    &mut self.editor.camera,
                    from,
                    pos,
                    pivot,
                    self.editor.pixels_per_point,
                );
            }
            // Nothing is held, so two things live here, and they are mutually
            // exclusive by construction: the Alt-held resize needs Alt down and
            // no button, and a polygon draft only exists once a click has landed
            // a vertex.
            //
            // The resize reads the pointer's travel from where Alt went down as
            // the size, absolutely rather than stepped per event. Both axes,
            // right and up bigger — the directions the zoom drag uses for
            // "more", resolved onto one distance by the same
            // `geom::drag_towards_more`.
            //
            // The draft case is a polygon whose gesture was interrupted, by a
            // middle drag to pan say, which takes the interaction over without
            // abandoning the outline. The rubber band still has to follow the
            // pointer, or the tool looks dead until the next click lands a
            // vertex somewhere unexpected.
            Interaction::Idle => {
                if let Some(resize) = &mut self.editor.brush_resize {
                    // `None` while the drag is waiting for a press: the circle
                    // has followed the pointer and the brush is untouched.
                    if let Some(size) =
                        resize.moved(pos, self.editor.brush.size, self.editor.camera.zoom)
                    {
                        self.editor.brush.size = size;
                    }
                } else if self.editor.selection_draft.is_some() {
                    let doc = self.editor.screen_to_doc(pos);
                    self.editor.selection_moved(doc);
                    self.editor.interaction = Interaction::Selecting;
                } else if self.editor.ui.tool == Tool::Path
                    && self.editor.path_tool.draft().is_some()
                {
                    // The rubber band from the last node to the pointer, which
                    // follows a hovering pen too: the hover comes through this
                    // same body. Exclusive with the two above, since a polygon
                    // draft is the Select tool's and the resize needs Alt. It
                    // asks for the frame and does not become an interaction,
                    // because nothing is held.
                    let doc = self.editor.screen_to_doc(pos);
                    self.editor.path_moved(doc, self.modifiers.shift_key());
                    rubber_band = true;
                } else {
                    // A transform handle, which is a third thing that lives in
                    // this arm — and is exclusive with the other two the same
                    // way, since a float only exists with the transform tool in
                    // hand and the resize needs Alt with nothing pressed. Shift
                    // constrains a corner to one scale on both axes, as it does
                    // everywhere else; a touch screen has no Shift to hold, so
                    // reading it here rather than passing `false` on the touch
                    // path costs a finger nothing and gives a pen with a
                    // keyboard beside it the constraint a mouse has.
                    dragging_float = self.transform_moved(pos, self.modifiers.shift_key());
                }
            }
        }

        self.editor.interaction != Interaction::Idle
            || dragging_float
            || rubber_band
            || self.editor.brush_resize.is_some()
    }

    /// The press was let go of, by a button coming up or a pen or a finger
    /// leaving the glass. Which of the two it was is not read here: the one
    /// release the two pointers used to settle differently, the brush-size
    /// drag, is settled off what the *press* resolved to.
    fn pointer_released(&mut self, pos: Vec2) {
        self.editor.cursor = pos;

        // A contact that was carrying the brush-size drag is the one gesture a
        // pen spells differently from a mouse, and this is where the difference
        // is settled: it travelled, so it was the resize; it did not, so it was
        // the tablet's Alt-click and therefore the eyedropper. See
        // `gesture::press`. Read off `pressed` rather than off whether this
        // was a contact, because under "press to resize" a mouse button
        // carries the drag too and its release has to be settled the same way
        // — and a mouse press that did *not* carry it has already ended the
        // drag, so the two readings agree wherever the old one applied.
        if let Some(resize) = self.editor.brush_resize
            && resize.pressed
        {
            if gesture::is_tap(resize.origin.distance(pos)) {
                // Put back the wobble the tap made of the size before reading
                // the colour: a click is not allowed to have resized anything.
                self.editor.brush.size = resize.from;
                // Through `pick_now` and not `take_sample`, so that
                // "one route in" is true of the function that claims it rather
                // than of two functions that happen to agree. It is still a
                // click: no `Interaction::Picking`, so nothing follows the
                // pointer afterwards — see `pick_now` for why a pen's Alt-tap
                // cannot be a drag.
                self.pick_now();
            }
            // Re-seat the drag where the nib left off. Alt is still held — the
            // gesture is armed until `ModifiersChanged` says otherwise — and
            // without this the next contact would measure from where Alt went
            // down and jump the size back.
            self.set_brush_resize(false);
            self.set_brush_resize(true);
            return;
        }

        // A handle let go of. This ends the drag and not the transform — unless
        // it was a click outside the box, which `Self::transform_release` is
        // what knows.
        self.transform_release();
        match self.editor.interaction {
            Interaction::Drawing => self.finish_stroke(),
            // The polygon is the one gesture a release does not end — it is a
            // sequence of clicks, and stopping on the first button-up would make
            // it a line every time. `selection_release` is what knows that, so
            // the interaction is left alone here.
            Interaction::Selecting => {
                let doc = self.editor.screen_to_doc(pos);
                self.editor.selection_release(doc);
            }
            // Ends here whatever the tool did with it. A path is a sequence of
            // presses like the polygon, but that sequence is kept in the
            // draft rather than in the interaction, so nothing is held between
            // one node and the next.
            Interaction::Pathing => {
                let doc = self.editor.screen_to_doc(pos);
                self.editor.path_release(doc);
                self.editor.interaction = Interaction::Idle;
            }
            // **No wildcard**, which is CLAUDE.md's "partial exhaustiveness is
            // worse than none" applied to the one enum in this file that gained
            // a variant. A `_` arm swallowed `Picking` silently and happened to
            // land on the right answer; the next variant may not be so lucky,
            // and the compiler had no opinion about it either way. Four arms
            // cost nothing and make adding a fifth a decision somebody has to
            // take here.
            //
            // `Picking` ends here rather than taking one last sample: what the
            // artist keeps is what the swatch was showing, which is
            // `pick_this_frame`'s rule and its docs have the argument.
            Interaction::Idle
            | Interaction::Panning
            | Interaction::Zooming
            | Interaction::Rotating
            | Interaction::Picking => self.editor.interaction = Interaction::Idle,
        }
    }

    fn request_redraw(&self) {
        if let Some(gfx) = self.gfx.as_ref() {
            gfx.window.request_redraw();
        }
    }

    /// The event loop finished on purpose.
    ///
    /// Takes this run's autosave marker down, which is the whole of how the
    /// *next* start tells a shutdown from a stop. Called from [`crate::run`]
    /// and nowhere else: `run_app` returns only when the loop was told to exit,
    /// so there is one place where that is known rather than one beside each of
    /// the four `event_loop.exit()` calls — an invariant enforced at four call
    /// sites is one that will be forgotten at the fifth.
    ///
    /// Deliberately not a `Drop`. A panic unwinds through destructors, so a
    /// `Drop` would remove the marker in exactly the case it exists to leave
    /// behind.
    pub fn ended_cleanly(&mut self) {
        self.editor.autosave.end_run();
    }
}

impl UmberApp {
    /// Wipe the slices of the layers the Path tool made, now.
    ///
    /// A recycled slice holds whatever the last layer in it left until it is
    /// cleared, and the clear is the renderer's: `Editor` makes the layer and
    /// has no `CanvasRenderer` to clear it with, so it can only queue the slot
    /// (`Editor::path_layers_made`). The question is then who drains the queue
    /// before anything reads that slice, and the readers are many: a save, an
    /// export, a copy or cut, an undo or redo, the autosave, the composite.
    /// Asking each of them to drain first is a rule enforced at every reader,
    /// the one that is forgotten at the next.
    ///
    /// So it runs at the end of every `window_event`, after the event was
    /// dispatched, and in `render` once the interface (which can land a path
    /// from the rail) has run and before anything there reads a slice. A
    /// landing can only come from an event or from a frame, and a reader
    /// sitting in a later event of the same pump finds the queue already
    /// drained, so "no reader sees an unwiped slice" is a property of these
    /// two calls rather than of each reader. `user_event` only asks for a
    /// frame, `about_to_wait` and `new_events` run no action that lands a
    /// path, and the actions the interface returns are carried out inside
    /// `render`, after its drain. With no device there is nothing to read a
    /// slice either, and the queue waits for one.
    fn drain_path_layers(&mut self) {
        if let Some(gfx) = self.gfx.as_mut() {
            wipe_new_layers(&mut self.editor, gfx);
        }
    }

    fn dispatch_window_event(&mut self, event_loop: &ActiveEventLoop, event: WindowEvent) {
        #[cfg(target_os = "android")]
        let event = back_is_escape(event);
        // A measurement draws a canvas that is not where the artist left it, so
        // no press may reach one. `Perf::input` has the rule, and a press is
        // what stops the run.
        if self.editor.perf.input(run_hand(&event)) {
            let Some(gfx) = self.gfx.as_mut() else { return };
            if let WindowEvent::CursorMoved { position, .. } = event {
                // Where the mouse is, is not a press: the next one is judged by
                // it, and it will not be said again if the hand stays still.
                let _ = gfx.egui_state.on_window_event(&gfx.window, &event);
                self.editor.cursor = Vec2::new(position.x as f32, position.y as f32);
                self.editor.last_cursor = self.editor.cursor;
            }
            gfx.window.request_redraw();
            return;
        }
        // winit reports the modifiers everywhere but here, where they arrive as
        // keys and nothing else. Said first, so that the key that follows finds
        // them held.
        #[cfg(target_os = "android")]
        {
            let held = match &event {
                WindowEvent::KeyboardInput { event: key, .. } => match key.physical_key {
                    PhysicalKey::Code(code) => {
                        modifiers_after(self.modifiers, code, key.state.is_pressed())
                    }
                    PhysicalKey::Unidentified(_) => self.modifiers,
                },
                WindowEvent::Focused(false) => ModifiersState::empty(),
                _ => self.modifiers,
            };
            if held != self.modifiers {
                self.dispatch_window_event(event_loop, WindowEvent::ModifiersChanged(held.into()));
            }
        }
        let Some(gfx) = self.gfx.as_mut() else { return };

        let response = gfx.egui_state.on_window_event(&gfx.window, &event);
        // egui-winit reports `repaint` for `RedrawRequested` itself, which is a
        // tautology: acting on it means every painted frame asks for the next
        // one, and `ControlFlow::Wait` never gets to wait. What egui genuinely
        // wants next is read from its `viewport_output` in `render`.
        if response.repaint && !matches!(event, WindowEvent::RedrawRequested) {
            gfx.window.request_redraw();
        }
        // The mouse's answer, from the position `CursorMoved` last reported.
        // Anything carrying its own position — a touch, a pen — must ask
        // `ui_owns_pointer` about *that* instead. See there.
        let ui_has_pointer = ui_owns_pointer(&self.editor, &gfx.egui_ctx, self.editor.cursor);
        let pivot = self.editor.canvas_pivot;

        // Settings → Input & pen is a live reading of this stream, so every
        // event is noted here — before the match, so a branch that returns
        // early still counts, and before dispatch, so `Editor::sample` has a
        // sample of its own to write the resolved pressure onto. Observation
        // only; see `inputlog`.
        self.editor.note_input(&event);

        match event {
            // Never an immediate exit. Closing the window is the one gesture
            // that can discard *every* open document at once, so it is refused
            // until each one with unsaved work has been accounted for — and the
            // question has to be answerable with "actually, no".
            WindowEvent::CloseRequested => {
                // A cutter mid-job goes on cutting what it was sent, so the
                // close waits for it. Before anything is settled or asked:
                // nothing about the documents changes for a close refused.
                if let Some(notice) = self.editor.cutter.close_refusal() {
                    self.editor.notice = Some(notice);
                    gfx.window.request_redraw();
                    return;
                }
                // A path being drawn becomes a layer first, so a kept path is
                // unsaved work the prompt below asks about.
                self.editor.settle_before_quitting();
                if self.editor.unsaved_documents().is_empty() {
                    event_loop.exit();
                } else {
                    self.editor.ui.quit_prompt = true;
                    gfx.window.request_redraw();
                }
            }

            // A zero on either axis skips the whole handler: wgpu refuses a
            // zero-area configure outright, and a window with no area is one
            // there is nothing to draw on anyway, so the surface keeps the
            // configuration it had. Wayland reports one while a window is
            // being mapped.
            //
            // No surface texture can be alive here — `render` presents or
            // drops its own before returning — so this may configure at once,
            // and going through `reconfigure_surface` also drops any request a
            // suboptimal frame left behind. That request named the *old* size.
            WindowEvent::Resized(size) => {
                if size.width > 0 && size.height > 0 {
                    gfx.config.width = size.width;
                    gfx.config.height = size.height;
                    gfx.reconfigure_surface();
                    gfx.window.request_redraw();
                }
            }

            // Dropping a file on the window is the gesture people already have
            // for this, and it reaches exactly the same importer the File menu
            // does — including its refusals, so an unsupported format explains
            // itself here too rather than silently doing nothing.
            WindowEvent::DroppedFile(path) => self.open_path(&path),

            WindowEvent::ModifiersChanged(m) => {
                let was_alt = self.modifiers.alt_key();
                self.modifiers = m.state();
                let alt = self.modifiers.alt_key();
                if alt != was_alt {
                    // Not over a measurement: see `Perf::input`.
                    let measuring = self.editor.perf.running();
                    self.set_brush_resize(alt && !ui_has_pointer && !measuring);
                }
            }

            // Losing the window ends every gesture, because **no gesture may
            // be left in a state only a release could end** — and after this
            // event no release is coming. A modifier let go of while another
            // window has the keyboard never reaches us, and neither does a
            // button.
            WindowEvent::Focused(false) => {
                // Alt can otherwise be "held" for ever after an Alt-Tab, so the
                // resize would still be live — and its circle still on the
                // canvas — when the window came back.
                self.set_brush_resize(false);
                // Space is the identical failure by a route `shortcuts::direct`
                // structurally cannot see: that rule keeps a *release* always
                // landing, and here there is no release at all. Come back from
                // an Alt-Tab and the pan override is armed with no key down.
                self.editor.space_down = false;
                // A stroke is the expensive one. Alt-Tab mid-stroke and
                // `Interaction::Drawing` and `stroke.is_active()` both stay set
                // for ever: `render`'s `quiet` requires both to be clear and
                // `Autosave::next_due` answers `None` while it is not, so **the
                // document is never autosaved again for the rest of the
                // session** — silently, with its tab still showing an unsaved
                // dot. Finish rather than cancel, for the reason
                // `gesture::supersedes_stroke` gives: the artist drew a visible
                // mark.
                self.finish_stroke();
                // A press the Path tool held, which no release will now end.
                self.editor.interrupt_path_gesture();
                // And the gestures that carry no stroke behind them. `quiet`
                // reads `Interaction` as well, so a pan or a zoom abandoned by
                // an Alt-Tab stalls the autosave exactly as a stroke does —
                // `finish_stroke` clears this itself, but only when there was a
                // stroke to finish.
                //
                // Deliberately *not* `cancel_selection_draft`: that takes the
                // draft away, and a polygon spans several clicks, so Alt-Tabbing
                // to look at a reference is precisely when somebody has one
                // half-drawn. Idle with a draft standing is an ordinary state
                // rather than a broken one — it is what a middle-drag to pan
                // already produces, and `pointer_moved`'s `Idle` arm keeps the
                // rubber band following the pointer.
                self.editor.interaction = Interaction::Idle;
            }

            // Switching input language changes what every key prints, and
            // therefore what every shortcut label should say. Taking the window
            // back is one of the two moments that follows such a switch; a key
            // press is the other, below. Both are on the input path
            // deliberately — see `keylayout`'s module docs for why the check
            // must not be on the drawing path instead.
            WindowEvent::Focused(true) => keylayout::forget_if_changed(),

            WindowEvent::KeyboardInput { event, .. } => {
                keylayout::forget_if_changed();
                // Punctuation dispatches on what the user's layout *prints*,
                // not on the US position winit names it by — otherwise Ctrl and
                // the key marked `+` zooms out on half the keyboards in Europe.
                // See `shortcuts::key_for_text`. A named or dead key reports no
                // character and keeps its position.
                let typed = match &event.logical_key {
                    winit::keyboard::Key::Character(text) => Some(text.as_str()),
                    _ => None,
                };
                let bound = |key| shortcuts::resolve(&self.bindings, key, self.modifiers).is_some();
                if let PhysicalKey::Code(code) = event.physical_key
                    && self.handle_keys(
                        shortcuts::dispatch_key(code, typed, bound),
                        event.state.is_pressed(),
                    )
                    && let Some(g) = self.gfx.as_ref()
                {
                    g.window.request_redraw();
                }
            }

            WindowEvent::CursorMoved { position, .. } => {
                let pos = Vec2::new(position.x as f32, position.y as f32);
                // A mouse event, so a mouse is what is driving the pointer:
                // the pen's dot gives way to the ordinary arrow. A pen sends
                // none of these — see `Editor::pen_pointer`.
                self.editor.pen_pointer = false;
                if self.pointer_moved(pos, None)
                    && let Some(g) = self.gfx.as_ref()
                {
                    g.window.request_redraw();
                }
            }

            WindowEvent::MouseInput { state, button, .. } => {
                let pressed = state == ElementState::Pressed;
                // A button is a mouse's, whatever moved the pointer last.
                self.editor.pen_pointer = false;
                // Middle-drag and space-drag always pan, whatever tool is
                // selected — muscle memory should not depend on the rail. Space
                // is the *left* button's override; a middle press already pans.
                let pan_button = button == MouseButton::Middle;
                let pos = self.editor.cursor;

                match (pressed, button) {
                    (true, MouseButton::Left | MouseButton::Middle) => {
                        self.pointer_pressed(
                            pos,
                            // A mouse has no pressure sensor. `PressureModel`
                            // is what turns that into a full-pressure stroke.
                            None,
                            gesture::Pointer {
                                tool: self.editor.ui.tool,
                                ui_owns: ui_has_pointer,
                                alt: self.modifiers.alt_key(),
                                space: self.editor.space_down && !pan_button,
                                shift: self.modifiers.shift_key(),
                                pan_button,
                                // A button, not a contact — which is the whole
                                // of how Alt keeps meaning the eyedropper here.
                                contact: false,
                                resizing: self.editor.brush_resize.is_some(),
                                press_resizes: self.editor.ui.resize_needs_press,
                            },
                        );
                    }
                    // Any other button still ends the brush-size drag: it is
                    // Alt with *nothing* down. Without this an Alt-click would
                    // pick a colour with the resize still live, so the
                    // eyedropper would leave a circle on the canvas and the next
                    // flick of the wrist would silently rescale the brush.
                    (true, _) => self.set_brush_resize(false),
                    // The middle button pans and nothing else, so its release
                    // has nothing to finish — but it may only end the pan it
                    // began. Writing `Idle` unconditionally is the same defect
                    // `gesture::supersedes_stroke` fixes, arriving from the
                    // other direction: middle-press to pan, left-press to draw,
                    // then let the middle button go, and this cleared the
                    // `Drawing` the stroke was dispatching on, so the left
                    // button coming up never finished it. That fix is what
                    // repairs the sequence; this is what stops the arm being
                    // able to break it again.
                    (false, MouseButton::Middle) => {
                        if self.editor.interaction == Interaction::Panning {
                            self.editor.interaction = Interaction::Idle;
                        }
                    }
                    (false, MouseButton::Left) => self.pointer_released(pos),
                    (false, _) => {}
                }
                if let Some(g) = self.gfx.as_ref() {
                    g.window.request_redraw();
                }
            }

            WindowEvent::MouseWheel { delta, .. } => {
                if ui_has_pointer {
                    return;
                }
                // Panning wants a distance and zooming wants a count of
                // notches. A wheel reports the second and a trackpad the first,
                // so both are worked out and each branch takes the one it means
                // — a trackpad's own pixels give it the fine-grained pan it is
                // for, rather than a distance rounded through a notch count.
                let scale = self.editor.pixels_per_point.max(1e-3);
                let (notches, pixels) = match delta {
                    MouseScrollDelta::LineDelta(x, y) => {
                        (Vec2::new(x, y), Vec2::new(x, y) * WHEEL_PAN_POINTS * scale)
                    }
                    MouseScrollDelta::PixelDelta(p) => {
                        let px = Vec2::new(p.x as f32, p.y as f32);
                        (px / WHEEL_PIXELS_PER_NOTCH, px)
                    }
                };

                if self.modifiers.control_key() || self.modifiers.super_key() {
                    // Zoom keeps the wheel, one modifier along. It is where
                    // every browser and document viewer puts it, and it is the
                    // only one of the three that has somewhere to anchor: the
                    // pointer.
                    let factor = WHEEL_ZOOM_STEP.powf(notches.y);
                    self.editor
                        .camera
                        .zoom_at(self.editor.cursor, factor, pivot);
                } else {
                    // Scrolling up shows what is above, which means the picture
                    // moves *down* — `pan_by_screen` takes the movement of the
                    // canvas, so the sign is already right. Shift swaps the
                    // axis without swapping that convention, so a roll upwards
                    // goes left.
                    //
                    // A horizontal wheel is honoured whether Shift is held or
                    // not, and reversed: rolling right is asking to see what is
                    // to the right, so the canvas goes left.
                    let by = if self.modifiers.shift_key() {
                        Vec2::new(pixels.y, 0.0)
                    } else {
                        Vec2::new(-pixels.x, pixels.y)
                    };
                    self.editor.camera.pan_by_screen(by);
                }
                if let Some(g) = self.gfx.as_ref() {
                    g.window.request_redraw();
                }
            }

            WindowEvent::Touch(touch) => {
                let pos = Vec2::new(touch.location.x as f32, touch.location.y as f32);
                // winit reports Force in either normalised or calibrated form;
                // `normalized` flattens both to 0..=1.
                let reported = touch.force.map(|f| f.normalized() as f32);
                // The one place to look when a tablet does nothing:
                // `RUST_LOG=umber_app=trace` says whether the pen is reaching
                // the application at all, and with what pressure. A driver in
                // "mouse mode" sends no touches and shows nothing here.
                log::trace!(
                    "touch {:?} id={} at {pos:?} force={reported:?}",
                    touch.phase,
                    touch.id
                );
                // Whatever else this event turns out to be, it came from a pen
                // or a finger rather than a mouse — which is what the canvas
                // draws its own cursor for.
                self.editor.pen_pointer = true;

                // Which of the six things a touch event can be. In
                // `gesture::contact` rather than in a chain of `if`s here,
                // because the two rules it carries — a `Moved` for an unknown
                // id is a hover, and a second contact is a pinch — were both
                // bugs, and neither can be reproduced on a machine with no
                // tablet. The counts are taken *before* the maps are touched,
                // so `down` includes this contact for a `Started`.
                let known = self.editor.touches.contains_key(&touch.id);
                let down = self.editor.touches.len() + usize::from(!known);
                let owner = self.editor.drawing_touch == Some(touch.id);

                match gesture::contact(touch.phase, down, known, owner) {
                    gesture::Contact::Press => {
                        self.editor.touches.insert(touch.id, pos);
                        // Against the touch's *own* position. It carries one and
                        // `Editor::cursor` does not follow it, so the mouse's
                        // answer would be about somewhere else entirely — see
                        // `ui_owns_pointer`. No window means no canvas, so the
                        // interface owns it by default.
                        let ui_owns = self
                            .gfx
                            .as_ref()
                            .is_none_or(|g| ui_owns_pointer(&self.editor, &g.egui_ctx, pos));
                        // The same decision the mouse press makes, from the same
                        // function. It used to be a second `match` on the tool
                        // here, which is how the Pan tool, the Zoom tool, Alt for
                        // the eyedropper and Alt for the brush-size drag all came
                        // to be reachable only by mouse — a pen produces none of
                        // the events the arm above handles.
                        let decision = self.pointer_pressed(
                            pos,
                            reported,
                            gesture::Pointer {
                                tool: self.editor.ui.tool,
                                ui_owns,
                                // A keyboard modifier reaches a pen user exactly
                                // as it reaches a mouse user, and this arm used
                                // to consult neither.
                                alt: self.modifiers.alt_key(),
                                space: self.editor.space_down,
                                shift: self.modifiers.shift_key(),
                                // No buttons on the glass.
                                pan_button: false,
                                contact: true,
                                resizing: self.editor.brush_resize.is_some(),
                                press_resizes: self.editor.ui.resize_needs_press,
                            },
                        );
                        // A press the interface took is not this contact's to
                        // follow. Deliberately *not* treated as a pinch either:
                        // one finger on a panel is not a gesture, and cancelling
                        // the stroke there threw away a stroke the other hand
                        // was in the middle of.
                        if decision != gesture::Press::Ignored {
                            self.editor.drawing_touch = Some(touch.id);
                        }
                    }
                    gesture::Contact::Pinch => {
                        self.editor.touches.insert(touch.id, pos);
                        // A second finger means the gesture was a pinch, not a
                        // stroke. Abandon whatever the first finger was making —
                        // all of them are gestures that must not half-happen
                        // because a hand landed on the glass. The transform's
                        // *float* survives it and only the drag is dropped: the
                        // picture is still there to be moved, and throwing it
                        // away because somebody pinched to look closer at it
                        // would be the opposite of what they asked for.
                        self.cancel_stroke();
                        self.editor.cancel_selection_draft();
                        // `Editor::transform_release` rather than this type's: a
                        // second finger landing must drop the drag *and* the
                        // pending "put it down", not carry it out. Nobody
                        // pinching to look closer meant to commit.
                        self.put_down_at = None;
                        self.editor.transform_release();
                        self.editor.drawing_touch = None;
                        // A node the first finger was placing goes with it: a
                        // pinch is not a node.
                        self.editor.interrupt_path_gesture();
                        // A pan or a zoom the first contact had begun goes with
                        // the rest of it. `cancel_stroke` resets this only where
                        // there was a stroke to cancel, and now that the Pan and
                        // Zoom tools answer a single contact there is a live
                        // `Interaction` here that no stroke ever produced — left
                        // set, it would go on panning off the second finger's
                        // every move.
                        self.editor.interaction = Interaction::Idle;
                        self.editor.pinched();
                    }
                    gesture::Contact::Hover => {
                        // A pen in range and off the glass. It is not a contact
                        // and is deliberately not recorded as one — see
                        // `gesture::contact` — but *where the pen is* is worth
                        // having, and it goes through the same body a mouse move
                        // takes, because a hover is exactly a mouse move with
                        // nothing held. The two things that live in that state —
                        // the brush-size circle following the hand, and a
                        // polygon's rubber band between clicks — used to stand
                        // still under a pen because this branch recorded the
                        // position and returned.
                        let previous = self.editor.last_cursor;
                        let wants_frame = self.pointer_moved(pos, None);
                        // `last_cursor` is the previous point of a *gesture* —
                        // what the pan and zoom drags measure against, and what a
                        // stroke's speed and therefore its simulated pressure
                        // come from — and a pen waved about in mid-air is none of
                        // those. Put back rather than never written, so that one
                        // body stays the only place a pointer move is
                        // interpreted.
                        self.editor.last_cursor = previous;
                        // A pen sends a few hundred of these a second, so the
                        // frame is asked for only where something that moved is
                        // actually drawn — over a panel or a menu this would be
                        // repainting an identical picture.
                        //
                        // This is a *narrowing* of what already happens rather
                        // than the thing that makes the hover paint: egui-winit
                        // has already asked for a repaint on the same event, so
                        // taking this out would cost frames and lose nothing.
                        // Do not go the other way and stop the pass-through as
                        // well. Under a pen the cursor is re-derived per frame
                        // and hidden by `syscursor` per frame, so a hover that
                        // stopped producing frames over a *panel* would leave
                        // whatever the last canvas frame asked for standing —
                        // which is no cursor at all, over the controls.
                        if wants_frame || self.editor.pointer_over_canvas(pos) {
                            self.request_redraw();
                        }
                        return;
                    }
                    gesture::Contact::Drag => {
                        self.editor.touches.insert(touch.id, pos);
                        // Dispatched on the `Interaction` the press set, not on
                        // the tool — which is what lets a contact drive the pan
                        // and the zoom, and what stops this arm being a second
                        // reading of what a drag means.
                        self.pointer_moved(pos, reported);
                    }
                    gesture::Contact::Pinching => {
                        self.editor.touches.insert(touch.id, pos);
                        self.editor.pinched();
                    }
                    gesture::Contact::Release => {
                        self.editor.touches.remove(&touch.id);
                        // The float stays up, exactly as it does when a mouse
                        // button comes up: the box is still there to be dragged
                        // again — unless the tap was a click outside it, which
                        // puts it down.
                        self.pointer_released(pos);
                        self.editor.drawing_touch = None;
                        self.editor.pinch = None;
                    }
                    gesture::Contact::Lift => {
                        self.editor.touches.remove(&touch.id);
                        self.editor.pinch = None;
                    }
                }
                // winit passes on no hover from Android, so once the last
                // contact is gone nothing is over the canvas to mark, and
                // nothing will come to say so. The dot would stand where the
                // finger left, on top of the mark it had just made.
                if cfg!(target_os = "android") && self.editor.touches.is_empty() {
                    self.editor.pen_pointer = false;
                }
                if let Some(g) = self.gfx.as_ref() {
                    g.window.request_redraw();
                }
            }

            WindowEvent::RedrawRequested => {
                #[cfg(target_os = "android")]
                if let Some(gfx) = &self.gfx {
                    // Asked for again on the display's next tick.
                    let Some(since) = gfx.pacer.frame(&gfx.gpu.device) else {
                        return;
                    };
                    self.editor.perf.wanted(since);
                }
                self.render();
            }

            _ => {}
        }
    }
}

impl ApplicationHandler<Wake> for UmberApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        // Back from being suspended, which only Android does: the window is a
        // new one and everything else is where it was left.
        if let Some(gfx) = self.gfx.as_mut() {
            gfx.follow_window();
            gfx.restore_surface();
            gfx.window.request_redraw();
            return;
        }

        // The window appears early and then sits unpainted until the rest of
        // this function has finished, so this is the number that decides
        // whether Umber needs a real loading screen. Logged rather than
        // measured once and written down, because it is a property of the
        // driver and the machine rather than of this code.
        let started = std::time::Instant::now();

        let attrs = Window::default_attributes()
            .with_title("Umber")
            // Per-platform, and quietly so: Windows uses it for the title bar,
            // X11 for the window list. Wayland ignores it entirely and takes
            // its icon from the `.desktop` file matching the app id, and on
            // macOS `set_window_icon` is documented as a no-op — there the icon
            // comes from the `.app` bundle's `Info.plist`. The executable
            // resource in `crates/umber-desktop/build.rs` is what gives
            // Explorer and the Start Menu an icon before the process starts.
            .with_window_icon(logo::window_icon())
            .with_inner_size(winit::dpi::LogicalSize::new(1440.0, 900.0));

        // Windows keeps a *second* icon per window, `ICON_BIG`, and that is the
        // one the taskbar and Alt-Tab draw. `with_window_icon` sets only
        // `ICON_SMALL`; winit's window class carries no icon either, so without
        // this the taskbar has nothing and Windows substitutes its generic
        // application icon. See `logo::taskbar_icon`.
        #[cfg(target_os = "windows")]
        let attrs = {
            use winit::platform::windows::WindowAttributesExtWindows;
            attrs.with_taskbar_icon(logo::taskbar_icon())
        };

        // Linux takes its icon from an installed `.desktop` file rather than
        // from the window, and finds that file by name — so a window with no
        // application id has no icon to be found, which is what Umber shipped
        // with. Wayland matches its app id against the entry's basename, which
        // is why this is the reverse-DNS `taskbar::APP_ID` and not "Umber".
        //
        // X11 matches the entry's `StartupWMClass` against the window's class
        // instead, and that file says `umber`, so the two platforms genuinely
        // want different strings here. `taskbar`'s tests pin both against the
        // packaging so a rename cannot quietly break either.
        //
        // Both traits spell it `with_name`, so both calls name their trait
        // explicitly. Written as a chain, the second one is ambiguous and does
        // not compile — and the tempting repair, dropping one `use`, would
        // silently set the same platform's name twice.
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "android")))]
        let attrs = {
            use winit::platform::wayland::WindowAttributesExtWayland;
            use winit::platform::x11::WindowAttributesExtX11;
            let attrs = WindowAttributesExtWayland::with_name(attrs, taskbar::APP_ID, "");
            WindowAttributesExtX11::with_name(attrs, "umber", "umber")
        };
        let window = Arc::new(
            event_loop
                .create_window(attrs)
                .expect("failed to create window"),
        );

        let window_ready = started.elapsed();

        // From here to the end of this function the window is on screen with
        // nothing in it, and most of the wait is the graphics driver's. The
        // splash paints it from the CPU — the only way to reach a window that
        // has no GPU surface yet. Each stage is shown *before* the work it
        // names, so the bar never claims progress that has not happened.
        let mut splash = Splash::new(window.clone(), self.editor.palette());
        splash.show(splash::Stage::Adapter);

        let instance = Gpu::create_instance();
        let surface = instance
            .create_surface(window.clone())
            .expect("failed to create surface");
        let gpu = pollster::block_on(Gpu::new(instance, Some(&surface)))
            .expect("failed to initialise GPU");

        // wgpu's default for an error nobody asked it to hand back is one log
        // line and a panic from inside `wgpu_core`. Routed here it keeps the
        // log line, gains Umber's own wording, and travels down the same path
        // as every other crash — which is what turns "wgpu error: Validation
        // Error" in a terminal into a box that names the file the artist's work
        // is in. It stays fatal; see `crash::device_error`.
        gpu.device
            .on_uncaptured_error(std::sync::Arc::new(crash::device_error));

        // What the crash report says the picture was drawn on. Recorded as soon
        // as there is a device, because "no device had been created" is itself
        // one of the more useful things a report can say.
        crash::note_adapter(&gpu.adapter.get_info());

        splash.adapter(&gpu.adapter.get_info());
        splash.show(splash::Stage::Surface);

        let size = window.inner_size();
        #[cfg_attr(not(target_os = "android"), allow(unused_mut))]
        let mut config = gpu.surface_config(&surface, size.width, size.height);
        // A late frame then replaces the one queued before it. Only where
        // something else keeps the frames to the display's rate: see `pace`.
        #[cfg(target_os = "android")]
        if surface
            .get_capabilities(&gpu.adapter)
            .present_modes
            .contains(&wgpu::PresentMode::Mailbox)
        {
            config.present_mode = wgpu::PresentMode::Mailbox;
        }
        surface.configure(&gpu.device, &config);
        self.editor.perf.machine = machine(&gpu, &surface, config.present_mode);

        splash.show(splash::Stage::Shaders);
        // Compiled once here; every further document clones the pipeline
        // handles out of this one. See `Graphics::add_canvas`.
        // At start-up the slot count is one and the speculative floor decides.
        // Asked of the stack rather than assumed, for the reason
        // `CanvasRenderer::for_document` gives.
        let mut canvas = CanvasRenderer::new(
            &gpu.device,
            &gpu.queue,
            UVec2::new(self.editor.doc.size.x, self.editor.doc.size.y),
            config.format,
            self.editor.layers.slot_capacity_needed(),
        );
        // This one renderer is built here rather than by `add_canvas`, so it
        // needs the same call: a renderer starts on transparency until it is
        // told what its document is on, and a new document is white.
        canvas.set_background(self.editor.doc.background);

        // Start blank rather than showing whatever the allocation held.
        let mut enc = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("init"),
            });
        canvas.clear_all_layers(&gpu.queue);
        canvas.clear_stroke(&gpu.device, &mut enc);
        gpu.queue.submit(Some(enc.finish()));

        splash.show(splash::Stage::Fonts);
        let egui_ctx = egui::Context::default();
        // egui scales its own interface on Ctrl+= / Ctrl+- / Ctrl+0 by default.
        // Here those are the canvas's zoom and Fit to view, and interface scale
        // is a slider in Settings — so egui would silently take a second action
        // on every one of them, growing the panels while the artist zoomed.
        // Turned off at the context rather than swallowed per key: key presses
        // are read off the winit event before egui is asked, so there is no
        // point in the dispatch where the press could be withheld from it.
        egui_ctx.options_mut(|o| o.zoom_with_keyboard = false);
        theme::install_fonts(&egui_ctx);
        let egui_state = egui_winit::State::new(
            egui_ctx.clone(),
            egui_ctx.viewport_id(),
            &window,
            Some(window.scale_factor() as f32),
            None,
            None,
        );
        let egui_renderer = egui_wgpu::Renderer::new(
            &gpu.device,
            config.format,
            egui_wgpu::RendererOptions::default(),
        );

        // Everything is ready, so the splash goes now — not when its bar
        // finishes. A progress bar that held the first frame back to complete
        // its own animation would be a lie about latency in an application that
        // exists for latency.
        splash.show(splash::Stage::Ready);
        drop(splash);

        // What the canvas dialogs may offer. `max_texture_dimension_2d` is the
        // number that decides whether a canvas can exist at all — past it,
        // creating the layer array is a validation error, which is fatal — and
        // `Limits::downlevel_defaults` guarantees only 2048 while
        // `using_resolution` raises exactly that limit from the adapter, so it
        // has to be read from the device rather than assumed. Read once here,
        // because it describes the machine and not any document; the import
        // path asks the same question of the same limit a few hundred lines up.
        self.editor
            .canvas_form
            .set_device_limit(gpu.device.limits().max_texture_dimension_2d);

        // Provisional: the real canvas region is not known until the first
        // frame has laid the panels out, which corrects both of these.
        self.editor.canvas_size = Vec2::new(config.width as f32, config.height as f32);
        self.editor.canvas_pivot = self.editor.canvas_size * 0.5;
        self.editor.fit_view();

        let mut canvases = HashMap::new();
        canvases.insert(self.editor.session.active_id(), canvas);

        self.gfx = Some(Graphics {
            #[cfg(target_os = "android")]
            pacer: crate::pace::Pacer::start(window.clone()),
            window,
            surface: Some(surface),
            #[cfg(target_os = "android")]
            surface_window: crate::android::window_id(),
            config,
            gpu,
            canvases,
            egui_ctx,
            egui_state,
            egui_renderer,
            // The surface was configured a few lines above, with the size the
            // window reported, so nothing is owed.
            reconfigure_pending: false,
            gpu_clock: None,
        });

        // A document from the command line, which is what a file association
        // amounts to once the shell has done its half. Here rather than where
        // the arguments were read, because `open_path` asks the device whether
        // the canvas can exist and there was no device until a few lines ago.
        //
        // A failure is already a notice on screen — `open_import` says why in
        // the importer's own words — so nothing is checked first and nothing is
        // reported twice. Umber still starts, with the blank document it would
        // have had, which is the same rule `parse_args` follows for a stray
        // argument: a painting application that refuses to open over a bad path
        // is a worse failure than one that opens.
        if let Some(path) = self.opening.take() {
            self.open_path(&path);
        }

        // Ask for the first frame explicitly. The platform usually sends one
        // unprompted as the window is shown, but "usually" is not a thing to
        // rest a blank window on — and nothing else here would ever wake the
        // loop, now that painting a frame no longer asks for another.
        self.request_redraw();

        // Split, because the two halves have very different characters and only
        // one of them is ours to improve: window creation is fast and constant,
        // while adapter enumeration and device creation are the graphics
        // driver's own start-up and dominate the total. `splash.rs` explains
        // what these numbers mean for the overlay it draws.
        log::info!(
            "window in {:.0} ms, GPU and fonts {:.0} ms more",
            window_ready.as_secs_f64() * 1000.0,
            (started.elapsed() - window_ready).as_secs_f64() * 1000.0
        );
    }

    /// Decide how long to sleep for.
    ///
    /// [`ControlFlow::Wait`] unless egui asked for a frame at a particular
    /// time — a hover fading, a caret blinking. Without this the only thing
    /// keeping those animations moving would be a redraw loop that never idles,
    /// which is what this replaced.
    /// A background job has reported. [`Self::render`] is what collects it; all
    /// this has to do is make a frame happen.
    fn user_event(&mut self, _event_loop: &ActiveEventLoop, _event: Wake) {
        self.request_redraw();
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // How an update ends. The Windows installer cannot replace a program
        // that is running, so handing it the package is only half of the update
        // — the other half is getting out of its way. A portable or AppImage
        // copy has already been replaced, and the new build is started here on
        // the way out.
        match self.editor.updates.take_exit_request() {
            Some(update::Exit::Restart) => match update::relaunch() {
                Ok(()) => {
                    event_loop.exit();
                    return;
                }
                // A restart that could not start anything must leave the copy
                // that is running running. The new build is in place either
                // way; it simply waits for the next start.
                Err(message) => self.editor.updates.restart_failed(message),
            },
            Some(update::Exit::Quit) => {
                event_loop.exit();
                return;
            }
            None => {}
        }
        // The quit prompt's answer. It is drawn from `ui::draw`, which has no
        // `ActiveEventLoop` — so it sets a flag and this is where the loop
        // actually stops, exactly as the update's own quit request does.
        if self.editor.quit_requested {
            event_loop.exit();
            return;
        }
        match self.repaint_at {
            Some(at) => event_loop.set_control_flow(ControlFlow::WaitUntil(at)),
            None => event_loop.set_control_flow(ControlFlow::Wait),
        }
    }

    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: winit::event::StartCause) {
        // The deadline set above has come round: egui wants the frame it asked
        // for. Nothing else wakes the loop on a timer.
        if matches!(cause, winit::event::StartCause::ResumeTimeReached { .. }) {
            self.repaint_at = None;
            self.request_redraw();
        }
    }

    fn suspended(&mut self, _event_loop: &ActiveEventLoop) {
        // Android, and nobody else. The window is going and the surface with
        // it; the device, the layers and a floating transform stay, because
        // none of them was ever the window's.
        //
        self.editor.perf.input(perf::Hand::Leaving);
        // Whatever the hand was doing ends here, as it does when a desktop
        // window loses the keyboard: there may be no release coming.
        self.finish_stroke();
        self.editor.interrupt_path_gesture();
        self.editor.touches.clear();
        self.editor.pinch = None;
        self.editor.interaction = Interaction::Idle;

        self.save_before_background();

        if let Some(gfx) = self.gfx.as_mut() {
            gfx.surface = None;
            // Nothing is drawn until the window is back, so nothing would put
            // this away, and it asks the chip two thousand times a second while
            // a frame is out.
            gfx.gpu_clock = None;
        }
        self.repaint_at = None;
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        self.dispatch_window_event(event_loop, event);
        // After the event, whatever it did and wherever its arm returned: see
        // `drain_path_layers`.
        self.drain_path_layers();
    }
}

/// What a window event is to a measurement of the machine: see [`perf::Hand`].
fn run_hand(event: &WindowEvent) -> perf::Hand {
    use perf::Hand;
    use winit::event::TouchPhase;
    match event {
        WindowEvent::MouseInput { state, button, .. } => {
            // A name no contact on the glass has: those count up from nothing.
            let which = u64::MAX
                - match button {
                    MouseButton::Left => 0,
                    MouseButton::Right => 1,
                    MouseButton::Middle => 2,
                    MouseButton::Back => 3,
                    MouseButton::Forward => 4,
                    MouseButton::Other(n) => 5 + u64::from(*n),
                };
            match state {
                ElementState::Pressed => Hand::Down(which),
                ElementState::Released => Hand::Up(which),
            }
        }
        WindowEvent::Touch(touch) => match touch.phase {
            TouchPhase::Started => Hand::Down(touch.id),
            TouchPhase::Moved => Hand::Other,
            TouchPhase::Ended | TouchPhase::Cancelled => Hand::Up(touch.id),
        },
        WindowEvent::KeyboardInput { event: key, .. } => key_hand(
            key.physical_key,
            key.state == ElementState::Pressed,
            key.repeat,
        ),
        WindowEvent::CursorMoved { .. }
        | WindowEvent::MouseWheel { .. }
        | WindowEvent::PinchGesture { .. }
        | WindowEvent::PanGesture { .. }
        | WindowEvent::DoubleTapGesture { .. }
        | WindowEvent::RotationGesture { .. }
        | WindowEvent::TouchpadPressure { .. } => Hand::Other,
        WindowEvent::Focused(false)
        | WindowEvent::Occluded(true)
        | WindowEvent::CloseRequested
        | WindowEvent::Destroyed => Hand::Leaving,
        _ => Hand::Not,
    }
}

/// The keyboard's half of [`run_hand`], apart because a winit key event cannot
/// be built outside winit.
fn key_hand(key: PhysicalKey, pressed: bool, repeat: bool) -> perf::Hand {
    use perf::Hand;
    let modifier = matches!(
        key,
        PhysicalKey::Code(
            KeyCode::ControlLeft
                | KeyCode::ControlRight
                | KeyCode::ShiftLeft
                | KeyCode::ShiftRight
                | KeyCode::AltLeft
                | KeyCode::AltRight
                | KeyCode::SuperLeft
                | KeyCode::SuperRight
        )
    );
    match (pressed, modifier) {
        (_, true) => Hand::Not,
        (true, false) if repeat => Hand::Again,
        (true, false) => Hand::Key,
        (false, false) => Hand::KeyUp,
    }
}

/// What the Performance page says about this machine, read once.
fn machine(gpu: &Gpu, surface: &wgpu::Surface<'_>, asked: wgpu::PresentMode) -> perf::Machine {
    let info = gpu.adapter.get_info();
    let modes = surface.get_capabilities(&gpu.adapter).present_modes;
    // Which of the two `AutoVsync` becomes, by the rule wgpu states for it.
    let present = if asked != wgpu::PresentMode::AutoVsync {
        asked
    } else if modes.contains(&wgpu::PresentMode::FifoRelaxed) {
        wgpu::PresentMode::FifoRelaxed
    } else {
        wgpu::PresentMode::Fifo
    };
    let has = |feature| gpu.adapter.features().contains(feature);
    perf::Machine {
        driver: [info.driver.as_str(), info.driver_info.as_str()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(", "),
        backend: match info.device_type {
            wgpu::DeviceType::Cpu => format!("{:?}, in software", info.backend),
            _ => format!("{:?}", info.backend),
        },
        adapter: info.name,
        present: format!("{present:?}"),
        timestamps: has(wgpu::Features::TIMESTAMP_QUERY),
        half_floats: has(wgpu::Features::SHADER_F16),
    }
}

/// What is held once `code` has gone down or come up.
#[cfg(any(target_os = "android", test))]
fn modifiers_after(
    mut held: ModifiersState,
    code: winit::keyboard::KeyCode,
    pressed: bool,
) -> ModifiersState {
    use winit::keyboard::KeyCode;
    let which = match code {
        KeyCode::ControlLeft | KeyCode::ControlRight => ModifiersState::CONTROL,
        KeyCode::ShiftLeft | KeyCode::ShiftRight => ModifiersState::SHIFT,
        KeyCode::AltLeft | KeyCode::AltRight => ModifiersState::ALT,
        KeyCode::SuperLeft | KeyCode::SuperRight => ModifiersState::SUPER,
        _ => return held,
    };
    held.set(which, pressed);
    held
}

/// Android's Back, as the Escape it means here: it shuts the menu or the dialog
/// in front and lets go of what is in hand. With nothing to let go of it does
/// nothing, so a swipe from the edge of the glass cannot close a painting.
#[cfg(target_os = "android")]
fn back_is_escape(mut event: WindowEvent) -> WindowEvent {
    use winit::keyboard::{Key, KeyCode, NamedKey};
    if let WindowEvent::KeyboardInput { event: key, .. } = &mut event
        && key.logical_key == Key::Named(NamedKey::BrowserBack)
    {
        key.logical_key = Key::Named(NamedKey::Escape);
        key.physical_key = PhysicalKey::Code(KeyCode::Escape);
    }
    event
}

/// The one statement of the wipe `UmberApp::drain_path_layers` argues for,
/// shared with `render`, which holds `gfx` borrowed where it drains.
fn wipe_new_layers(editor: &mut Editor, gfx: &mut Graphics) {
    editor.take_path_layers(|id, slot| {
        if let Some(canvas) = gfx.canvases.get_mut(&id) {
            canvas.clear_layer(&gfx.gpu.queue, slot);
        }
    });
}

/// The keyboard commands that raise a file picker.
#[derive(Clone, Copy)]
enum FileCommand {
    Save,
    SaveAs,
    PrintSheet,
}

/// What a document with no file of its own is offered to be saved as.
///
/// One opened out of another format is called by that file's name, so its
/// extension comes off: `photo.png` is offered as `photo.ora`. Any other dot in
/// a title is part of the title.
fn suggested_name(title: &str) -> String {
    let path = Path::new(title);
    let read_from = path.extension().is_some_and(|e| {
        umber_core::docimport::supported_extensions()
            .iter()
            .any(|known| e.eq_ignore_ascii_case(known))
    });
    let stem = match path.file_stem() {
        Some(stem) if read_from => stem.to_string_lossy(),
        _ => title.into(),
    };
    format!("{stem}.{}", docformat::EXTENSION)
}

/// The file's own name, for a message written to the user.
fn file_name_of(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// One layer as an explicit Save writes it.
///
/// A free function rather than a closure inside the save, so that what it
/// carries can be **tested by value** — and this is not tidiness. The guard
/// over the two `SaveLayer` construction sites is textual: it counts the sites
/// and requires each to state `effects:`. That catches the line being
/// *deleted* and is defeated by one that still names the field while passing
/// nothing. `effects: &[]` is both what this path held before it was wired and
/// what `..SaveLayer::new(…)` still defaults to, so it is the likelier
/// regression of the two, and it was the one nothing caught.
/// `a_save_carries_the_effects_the_layer_holds` closes it.
///
/// The autosave's equivalent already had a behavioural test
/// (`effects_are_snapshotted_when_the_capture_begins_not_when_it_is_written`),
/// which is why only this half was exposed — two paths sharing a rule do not
/// share a guard unless somebody arranges it.
fn save_layer<'a>(
    layer: &'a umber_core::Layer,
    px: Canvas<'a>,
    mask: Option<Canvas<'a>>,
) -> SaveLayer<'a> {
    SaveLayer {
        visible: layer.visible,
        opacity: layer.opacity,
        mask,
        // Straight off the layer, because a save reads the stack it is looking
        // at. The autosave cannot do this — its pixels arrive over several
        // frames, so its metadata is snapshotted when the capture begins — and
        // the two have to write the same file. See `autosave::LayerMeta`.
        effects: layer.effects(),
        // Straight off the layer for the same reason, and the field whose
        // absence is silent: `..SaveLayer::new` writes `None`, so a document
        // that opened carrying `umber-text` would be written back as plain
        // paint with nothing said. `docformat` takes the fingerprint from the
        // image *this* save is writing, so nothing stale can be handed over.
        text: layer.text(),
        // And the paths, for the same reason and with the same silence: a save
        // that forgot this would write a vector layer back as an ordinary one,
        // and nothing would say a layer had stopped being editable.
        vector: layer.vector(),
        clipped: layer.clipped,
        locked: layer.locked,
        link: layer.link,
        depth: layer.depth,
        folder: layer.is_folder(),
        ..SaveLayer::new(&layer.name, layer.blend, px)
    }
}

/// Where an explicit Save reads its canvas-sized buffers from.
///
/// One at a time, off the GPU, in the order the archive wants them. That is the
/// whole of why a save no longer holds the stack: at
/// `docs/perf/formats-and-host-memory.md`'s reference canvas a layer is 400 MB,
/// so twenty-four of them held at once was ten gigabytes and what is resident
/// now does not follow the layer count at all.
///
/// **Not "one canvas" — about two.** `docformat`'s `trim` crops each layer to
/// its content rectangle and owns what it produces, so the fetched buffer and
/// the trimmed copy are both alive for a moment, and §10.1 lists that copy as a
/// row of its own. `crates/umber-core/tests/save_peak.rs` measures the whole of
/// it rather than reasoning about it, and is the figure to quote.
///
/// **It changes nothing about the readback itself.** `read_layer_rect` still
/// blocks and is still called once per slice — that is the price of a format
/// that keeps layers, and it is why a save is the only thing that may call it.
/// What moved is when each call happens: as the writer reaches that layer,
/// rather than all of them up front.
///
/// It carries slots rather than `&Layer`s so nothing here can be tempted into
/// re-deriving what `save_layer` already wrote into the document — the two are
/// built from the same `stack.iter()` in the same order, and a slot is what a
/// readback actually needs.
struct SaveSource<'a> {
    canvas: &'a CanvasRenderer,
    gpu: &'a Gpu,
    rect: PixelRect,
    /// Layer slice per stack entry; `None` for a folder, which holds none.
    slots: Vec<Option<u32>>,
    /// Mask slice per stack entry, where there is one.
    masks: Vec<Option<u32>>,
    /// The draw list the flattened preview is composited from — the *baked* one,
    /// so `mergedimage.png` shows the effects the screen shows. See
    /// `App::baked_draws`.
    merged_draws: Vec<LayerDraw>,
}

impl SaveSource<'_> {
    /// One slice off the GPU, or a refusal.
    ///
    /// The sentence the artist sees is not this one — `docformat::resolve`
    /// replaces it with the layer's *name*, which this side does not have, and
    /// a source asked in indices would otherwise refuse a document by a number
    /// nobody has seen. What is written here is what a direct caller gets.
    fn read(
        &self,
        slot: Option<u32>,
        what: impl FnOnce() -> String,
    ) -> Result<Cow<'_, [u8]>, docformat::SaveError> {
        // A slot the stack does not hold cannot be reached from the save — the
        // document was built from the same iteration this was — and it is
        // refused rather than read as an empty layer, because a document
        // silently saved with a blank layer is worse than one not saved at all.
        let Some(slot) = slot else {
            return Err(docformat::SaveError::NotSupplied { what: what() });
        };
        Ok(Cow::Owned(self.canvas.read_layer_rect(
            &self.gpu.device,
            &self.gpu.queue,
            slot,
            self.rect,
        )))
    }
}

impl docformat::Canvases for SaveSource<'_> {
    fn layer(&mut self, index: usize) -> Result<Cow<'_, [u8]>, docformat::SaveError> {
        self.read(self.slots.get(index).copied().flatten(), || {
            format!("pixels of stack entry {index}, which holds no slice")
        })
    }

    fn mask(&mut self, index: usize) -> Result<Cow<'_, [u8]>, docformat::SaveError> {
        self.read(self.masks.get(index).copied().flatten(), || {
            format!("mask of stack entry {index}, which holds no slice")
        })
    }

    fn merged(&mut self) -> Result<Cow<'_, [u8]>, docformat::SaveError> {
        // The flattened preview the format requires comes from the same
        // composite pass the screen uses, so it cannot disagree with it — and
        // from the same *draw list*, effects included, which is the other half
        // of that and is not free: see `App::baked_draws`.
        //
        // Asked last, after every layer's PNG is already on disk, so it is never
        // resident beside one.
        Ok(Cow::Owned(self.canvas.export_rgba(
            &self.gpu.device,
            &self.gpu.queue,
            &self.merged_draws,
        )))
    }
}

/// Make sure a chosen path ends in the extension Umber saves with.
///
/// Not every platform's save dialog appends the filter's extension, and a
/// document written as plain `sketch` would never open again: `docimport`
/// dispatches on the extension, so a file with none is refused by name before
/// it is ever read.
///
/// The suffix is appended rather than substituted. `with_extension` would turn
/// a deliberate `sketch.v2` into `sketch.ora`, quietly renaming the file the
/// user asked for.
fn with_extension(path: PathBuf) -> PathBuf {
    if docformat::is_named_as_document(&path) {
        return path;
    }
    let mut name = path.into_os_string();
    name.push(".");
    name.push(docformat::EXTENSION);
    PathBuf::from(name)
}

/// Put a patch back on the canvas and hand back the patch that undoes *that*.
///
/// The one place undo and redo differ is which stack the result goes on, so the
/// pixels are moved here rather than twice. Piece by piece, over exactly the
/// rectangles that were captured: the pixels between them were never part of
/// the edit, and reading or writing them would be work in proportion to a
/// bounding box this whole scheme exists to stop paying for.
///
/// The read blocks, once, for all the pieces together. Acceptable on an
/// explicit undo and nowhere near the drawing loop — the same rule the capture
/// at pointer-up lives by.
fn swap_patch(canvas: &mut CanvasRenderer, gpu: &Gpu, patch: &PixelPatch) -> PixelPatch {
    let rects: Vec<PixelRect> = patch.pieces().iter().map(|p| p.rect).collect();
    let current = canvas.read_layer_pieces(&gpu.device, &gpu.queue, patch.slot, &rects);
    for piece in patch.pieces() {
        canvas.write_layer_rect(
            &gpu.device,
            &gpu.queue,
            patch.slot,
            piece.rect,
            &piece.bytes(),
        );
    }
    let pieces = rects
        .iter()
        .zip(current)
        .map(|(rect, bytes)| PatchPiece::new(*rect, bytes))
        .collect();
    PixelPatch::from_pieces(patch.rect, patch.slot, pieces)
}

/// Put `was` on the layer holding `slot`, and hand back the record it had.
///
/// **The layer is found by the slot and never by a position.** Stack order is a
/// `Vec` order — a reorder moves every row and moves no slot — so an entry that
/// recorded where the layer *sat* would put the caption on whichever layer had
/// since moved into that row. A slot cannot change hands while a patch naming it
/// is held, which is exactly what parking a deleted slice buys.
///
/// A layer that has left the stack answers `None` and takes the record with it:
/// the patch beside it no longer names anything either, so there is nowhere the
/// record could go that would not be somewhere it does not belong.
///
/// A free function so `App::reverse`'s riskiest line can be driven without an
/// `UmberApp`, which cannot be built in a test — the same reason
/// [`paste_refusal`] is one. The history module's own model of this arm
/// hard-codes index 0 and therefore cannot see any of it.
fn swap_text_at_slot(
    layers: &mut umber_core::LayerStack,
    slot: u32,
    was: Option<Box<umber_core::TextObject>>,
) -> Option<Box<umber_core::TextObject>> {
    let at = layers
        .layers()
        .iter()
        .position(|l| l.slot() == Some(slot))?;
    let held = layers.take_text(at);
    if let Some(text) = was {
        // `set_text` refuses a folder, and a folder holds no slot, so the layer
        // found above cannot be one.
        layers.set_text(at, *text);
    }
    held
}

/// `App::reverse`'s vector arm, as a function so it can be driven without an
/// `UmberApp`, which cannot be built in a test.
///
/// `Err` hands the record back when no layer holds the slot, so a refused step
/// loses nothing and the entry returns to the stack it came from.
fn reverse_vector(
    layers: &mut umber_core::LayerStack,
    slot: u32,
    was: Option<Box<umber_core::VectorObject>>,
) -> Result<EditBody, EditBody> {
    match layers.restore_vector(slot, was) {
        Ok(previous) => Ok(EditBody::Vector {
            slot,
            was: previous,
        }),
        Err(was) => Err(EditBody::Vector { slot, was }),
    }
}

/// The smallest rectangle holding both.
///
/// A free function so the arithmetic is checked without a device, which is what
/// `docs`' division between a model and what paints it asks for everywhere else.
/// Both are already clamped to the canvas by the callers that produce them —
/// `Transform::dest_rect` and `Placed::layer_rect` — so a union of the two is
/// inside it too, and there is nothing here to clamp again.
fn union_rect(a: PixelRect, b: PixelRect) -> PixelRect {
    let x = a.x.min(b.x);
    let y = a.y.min(b.y);
    let right = (a.x + a.width).max(b.x + b.width);
    let bottom = (a.y + a.height).max(b.y + b.height);
    PixelRect {
        x,
        y,
        width: right - x,
        height: bottom - y,
    }
}

/// Is every pixel of `outer` that lies **outside** `inner` fully transparent?
///
/// `bytes` is `outer`'s own pixels, row-major, four bytes each, in the layer's
/// premultiplied form — where an alpha of zero is the one value that cannot be
/// hiding a colour.
///
/// What this decides is whether a text layer may grow. A record is only ever
/// made where the placement landed on nothing, and the paint gate keeps that
/// true inside the rectangle the text occupies; what neither covers is the part
/// of the new rectangle that was never inside the old one, where the artist may
/// have painted before the text was placed. Clearing that to make room would
/// destroy paint with no way back, because alpha compositing is not invertible.
///
/// `inner` is an `Option` because a placement's destination can fall entirely
/// off the canvas; `None` means the whole of `outer` has to be clear.
///
/// A free function for [`union_rect`]'s reason, and it is the half of the
/// invariant with an argument behind it rather than a rectangle.
fn rect_is_clear_outside(outer: PixelRect, inner: Option<PixelRect>, bytes: &[u8]) -> bool {
    if bytes.len() as u64 != outer.area() * 4 {
        // A short read is not permission. Refusing is the safe direction: the
        // artist is told the text cannot grow, rather than paint being cleared
        // on the strength of pixels nobody looked at.
        return false;
    }
    for row in 0..outer.height {
        for col in 0..outer.width {
            let (x, y) = (outer.x + col, outer.y + row);
            if let Some(inner) = inner
                && x >= inner.x
                && x < inner.x + inner.width
                && y >= inner.y
                && y < inner.y + inner.height
            {
                continue;
            }
            let at = ((row * outer.width + col) * 4 + 3) as usize;
            if bytes[at] != 0 {
                return false;
            }
        }
    }
    true
}

/// Copy `src`, which covers `from`, into `dest`, which covers `to`.
///
/// Four bytes a pixel, row-major, and `from` is assumed inside `to` — every
/// caller builds `to` as a union that contains it. Rows are copied whole rather
/// than pixel by pixel, so a caption is one `copy_from_slice` per scanline.
fn blit_into(dest: &mut [u8], to: PixelRect, src: &[u8], from: PixelRect) {
    let width = from.width.min(to.width) as usize * 4;
    for row in 0..from.height {
        let y = from.y + row;
        if y < to.y || y >= to.y + to.height || from.x < to.x {
            continue;
        }
        let d = (((y - to.y) * to.width + (from.x - to.x)) * 4) as usize;
        let s = (row * from.width * 4) as usize;
        if d + width <= dest.len() && s + width <= src.len() {
            dest[d..d + width].copy_from_slice(&src[s..s + width]);
        }
    }
}

/// What to tell somebody whose Ctrl+Z or Ctrl+Y met a canvas flip a locked
/// layer refuses.
///
/// A free function for [`paste_refusal`]'s reason, and phrased for
/// [`paste_refusal`]'s shape: it names what did **not** happen first, then why,
/// then the one thing that would let it happen. Without the last clause an
/// artist is told an operation is refused with nothing to do about it, and the
/// remedy is two panels away.
///
/// `step` is "undone" or "put back", so the box does not say "undone" over a
/// redo. One string rather than a direction enum: the sentence is the only place
/// the difference shows, and a second enum for it would be a thing to keep in
/// step with `StepGate` for no gain.
///
/// **It says "that step", not "nothing".** The first draft opened "Nothing was
/// undone.", which is [`paste_refusal`]'s shape and is *false on the History
/// module's route*: `jump_history` walks single steps and stops at the first
/// refusal, so a click on a row below a flip genuinely undoes the strokes above
/// it and then raises this. A box telling somebody nothing happened while two of
/// their strokes have just come off the canvas is the failure
/// `no_row_claims_a_copy_is_complete` exists to prevent, one storey down. The
/// keyboard route reads identically well either way, so nothing was traded for
/// it. Found by a critic; the guard had pinned the false wording in place.
///
/// The reason clause is [`editor::FLIP_LOCKED_REASON`]'s, shared with the three
/// menu rows that say the same thing. The wording has no em-dash in it, which is
/// the rule for everything the interface draws rather than a preference about
/// this box.
fn flip_step_refusal(step: &'static str, why: FlipRefusal) -> Notice {
    match why {
        FlipRefusal::Locked => Notice {
            title: "A layer is locked".into(),
            lines: vec![format!(
                "That step was not {step}. It is a canvas flip. {} and try again.",
                editor::FLIP_LOCKED_REASON
            )],
        },
        FlipRefusal::NewerPaths => Notice {
            title: NEWER_PATHS_TITLE.into(),
            lines: vec![format!(
                "That step was not {step}. It is a canvas flip. {}",
                editor::FLIP_NEWER_PATHS
            )],
        },
    }
}

/// The title of every notice a record from a newer Umber raises.
const NEWER_PATHS_TITLE: &str = "Paths from a newer Umber";

/// What a refused flip command says. Exhaustive, so a third reason has to be
/// worded before it can be raised.
fn flip_refusal_notice(why: FlipRefusal) -> Notice {
    match why {
        FlipRefusal::Locked => Notice {
            title: "A layer is locked".into(),
            lines: vec![format!(
                "The canvas was not flipped. {} and try again.",
                editor::FLIP_LOCKED_REASON
            )],
        },
        FlipRefusal::NewerPaths => Notice {
            title: NEWER_PATHS_TITLE.into(),
            lines: vec![editor::FLIP_NEWER_PATHS.to_string()],
        },
    }
}

/// What a refused resize says. One reason, `Editor::resize_refused`'s.
fn resize_refusal_notice() -> Notice {
    Notice {
        title: NEWER_PATHS_TITLE.into(),
        lines: vec![editor::RESIZE_NEWER_PATHS.to_string()],
    }
}

/// The cut's sentence for a vector layer, a const for the reason the paste's is:
/// a test reads the sentence a lost line continuation would pad with spaces.
const CUT_VECTOR_LINE: &str =
    "Nothing was cut. This is a vector layer. Cut from an ordinary layer instead.";

/// A const and not a literal in the match, so a test can read the sentence a
/// lost line continuation would otherwise pad with spaces.
const PASTE_VECTOR_LINE: &str =
    "Nothing was pasted. This is a vector layer. Paste onto an ordinary layer instead.";

/// What a lift with the transform tool says on a vector layer. A lift has no
/// pixels to take there, and the layer has no paths to move yet.
const LIFT_VECTOR_LINE: &str = "This is a vector layer. There is nothing here to move yet.";

/// What a lift's notice is about, so it can be said once rather than per press.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LiftKey {
    document: crate::session::DocId,
    /// [`umber_core::Layer::id`], which survives a reorder where an index does
    /// not. `None` for an empty stack.
    layer: Option<u32>,
    tool: Tool,
}

/// **A transform-tool press on a vector layer says so once, not once a press.**
///
/// The lift's notice is the one a press on the canvas raises, and a press
/// happens every time the pen goes down: unlatched, each one raised the same
/// modal over the canvas again, which is the dialog-that-keeps-coming-back the
/// autosave's "say it once" rule refuses. So the notice latches on the
/// [`LiftKey`] it was raised for and stays quiet until the active layer, the
/// tool or the document changes, which [`LiftNotice::observe`] is told every
/// frame. A paste is not latched: it is a command with one outcome and always
/// says so.
///
/// A model with no window in it, so the rule is a test rather than a sentence.
#[derive(Clone, Copy, Debug, Default)]
struct LiftNotice {
    said_for: Option<LiftKey>,
}

impl LiftNotice {
    /// Should a lift refused at `key` raise its notice? True the first time,
    /// and latches so the next press at the same key is quiet.
    fn due(&mut self, key: LiftKey) -> bool {
        let due = self.said_for != Some(key);
        self.said_for = Some(key);
        due
    }

    /// Re-arm when what is in hand is no longer what the notice was about.
    fn observe(&mut self, now: LiftKey) {
        if self.said_for.is_some_and(|said| said != now) {
            self.said_for = None;
        }
    }
}

/// What a lift (a press with the transform tool, not a paste) says about a
/// refusal, if anything.
///
/// A paste always says so, in [`paste_refusal`]'s words. A lift is a press on
/// the canvas and happens every time the pen goes down, so it stays silent for
/// every reason except the vector layer, which the artist asked for by choosing
/// the transform tool on a layer that has nothing to lift, and even that is
/// said once rather than per press ([`LiftNotice`]). Exhaustive with no
/// catch-all, so a fifth refusal has to decide which of the two it is.
fn float_refusal_notice(why: EditRefusal, paste: bool) -> Option<Notice> {
    if paste {
        return Some(paste_refusal(why));
    }
    match why {
        EditRefusal::Vector => Some(Notice {
            title: "This is a vector layer".to_string(),
            lines: vec![LIFT_VECTOR_LINE.to_string()],
        }),
        // Locked, a folder and nothing selected are ordinary states a press
        // lands on; `Text` is let through the gate for a lift, so it never
        // arrives here at all.
        EditRefusal::Locked | EditRefusal::Folder | EditRefusal::Text | EditRefusal::Missing => {
            None
        }
    }
}

/// What a refused cut says, or `None` where the refusal is silent.
///
/// A folder is a perfectly ordinary thing to have selected and nothing is
/// selected only by accident, so both stay quiet; the other three say what did
/// not happen. Exhaustive with no catch-all, and a free function so the
/// sentence that is *shown* is the one a test can read.
fn cut_refusal(why: EditRefusal) -> Option<Notice> {
    let (title, line) = match why {
        EditRefusal::Locked => (
            "The layer is locked",
            "Nothing was cut. Unlock the layer in the Layers panel, or select another one, and cut again.",
        ),
        EditRefusal::Text => (
            "This layer holds text",
            "Nothing was cut. The text on this layer can still be set again, so nothing may be taken out of it. Convert it to paint in the Text panel, or select another layer.",
        ),
        EditRefusal::Vector => ("This is a vector layer", CUT_VECTOR_LINE),
        EditRefusal::Folder | EditRefusal::Missing => return None,
    };
    Some(Notice {
        title: title.to_string(),
        lines: vec![line.to_string()],
    })
}

/// What to tell somebody whose paste was refused.
///
/// A free function for the reason [`combined_selection_op`] is one: the sentences
/// are the part that can be wrong, and a sentence read out of a running window is
/// not a test anybody can run on CI — `UmberApp` needs an `EventLoopProxy` and
/// therefore an event loop, so `begin_float` itself cannot be driven headlessly.
///
/// **Exhaustive with no catch-all**, so a fifth [`EditRefusal`] cannot arrive
/// without somebody writing what it means for a paste. The wording is the
/// paste's own rather than [`EditRefusal::reason`]'s: that one is written for a
/// painting gesture, and this has to say what was *not pasted* and where to go.
fn paste_refusal(why: EditRefusal) -> Notice {
    let (title, line) = match why {
        EditRefusal::Locked => (
            "The layer is locked",
            "Nothing was pasted. Unlock the layer in the Layers panel, or select \
             another one, and paste again.",
        ),
        EditRefusal::Folder => (
            "A folder is selected",
            "Nothing was pasted. A folder holds no pixels. Select a layer in the \
             Layers panel and paste again.",
        ),
        // The record describes the pixels under it, so pasting over them would
        // leave it naming a picture it did not make — and a save fingerprints
        // the pixels it is writing, so the reader's own guard against a record
        // that has come adrift would agree with the paste and re-render over it.
        EditRefusal::Text => (
            "This layer holds text",
            "Nothing was pasted. The text on this layer can still be set again, so \
             nothing may be pasted over it. Convert it to paint in the Text panel, \
             or select another layer.",
        ),
        EditRefusal::Vector => ("This is a vector layer", PASTE_VECTOR_LINE),
        EditRefusal::Missing => (
            "No layer is selected",
            "Nothing was pasted. Select a layer in the Layers panel and paste again.",
        ),
    };
    Notice {
        title: title.to_string(),
        lines: vec![line.to_string()],
    }
}

/// The rule [`App::selection_op`] applies, as a pure function of what was held
/// and what the strip is set to.
///
/// A free function for the reason `gesture::press` is one: the interesting part
/// is a small matrix, and the matrix is only checkable if it can be stated
/// without a window and without a `winit::Modifiers`. It stays here rather than
/// in `umber_core::selection` because *which* modifier means which is the
/// interface's decision — it has to be reconciled with what Alt already does on
/// this canvas — and that is what `SelectionOp`'s own docs say.
fn combined_selection_op(add: bool, subtract: bool, setting: SelectionOp) -> SelectionOp {
    match (add, subtract) {
        (true, true) => SelectionOp::Intersect,
        (true, false) => SelectionOp::Add,
        (false, true) => SelectionOp::Subtract,
        (false, false) => setting,
    }
}

#[cfg(test)]
mod tests {

    /// What a measurement takes for itself and what it lets through. A frame
    /// asked for and a release must always get through: without the first
    /// nothing is drawn again, and without the second a button is down for ever.
    #[test]
    fn a_measurement_takes_the_hand_and_nothing_else() {
        use perf::Hand;
        use winit::event::{DeviceId, Force, Touch, TouchPhase};
        let device_id = DeviceId::dummy();
        let mouse = |state, button| {
            run_hand(&WindowEvent::MouseInput {
                device_id,
                state,
                button,
            })
        };
        let touch = |phase, id| {
            run_hand(&WindowEvent::Touch(Touch {
                device_id,
                phase,
                location: winit::dpi::PhysicalPosition::new(4.0, 5.0),
                force: None::<Force>,
                id,
            }))
        };
        let Hand::Down(left) = mouse(ElementState::Pressed, MouseButton::Left) else {
            panic!("a press is a press");
        };
        assert_eq!(
            mouse(ElementState::Released, MouseButton::Left),
            Hand::Up(left)
        );
        assert_ne!(
            mouse(ElementState::Pressed, MouseButton::Right),
            Hand::Down(left)
        );
        assert_eq!(touch(TouchPhase::Started, 8), Hand::Down(8));
        assert_eq!(touch(TouchPhase::Moved, 8), Hand::Other);
        assert_eq!(touch(TouchPhase::Ended, 8), Hand::Up(8));
        assert_eq!(touch(TouchPhase::Cancelled, 8), Hand::Up(8));

        let key = |code, pressed, repeat| key_hand(PhysicalKey::Code(code), pressed, repeat);
        assert_eq!(key(KeyCode::Escape, true, false), Hand::Key);
        assert_eq!(key(KeyCode::Escape, true, true), Hand::Again);
        assert_eq!(key(KeyCode::Escape, false, false), Hand::KeyUp);
        assert_eq!(key(KeyCode::AltLeft, false, false), Hand::Not);
        assert_eq!(key(KeyCode::ShiftLeft, true, false), Hand::Not);

        for leaving in [
            WindowEvent::Focused(false),
            WindowEvent::Occluded(true),
            WindowEvent::CloseRequested,
        ] {
            assert_eq!(run_hand(&leaving), Hand::Leaving, "{leaving:?}");
        }
        for through in [
            WindowEvent::RedrawRequested,
            WindowEvent::Focused(true),
            WindowEvent::Resized(winit::dpi::PhysicalSize::new(3, 4)),
            WindowEvent::ModifiersChanged(ModifiersState::ALT.into()),
        ] {
            assert_eq!(run_hand(&through), Hand::Not, "{through:?}");
        }
    }

    /// **Review Focus 2 at the keyboard's and the menu's route: undo and redo
    /// reach the history only through `undo_command` and `redo_command`.**
    ///
    /// A source scan, and it says so. The decision those two make is the whole
    /// of `Editor::path_key`, which needs no device and is driven by
    /// `undo_with_a_draft_up_pops_a_node_and_leaves_the_history_alone`; what
    /// is left on `UmberApp` is the GPU half of an undo and an event loop to
    /// own it, so nothing here can call it. What can be checked is that no
    /// third door reaches `undo` or `redo` past the draft. `jump_history` is
    /// the one other caller and is a click on a History row, which names a
    /// position rather than asking for one step.
    #[test]
    fn undo_and_redo_reach_the_history_only_past_the_draft() {
        let source = include_str!("app.rs");
        let body = &source[..source
            .find(concat!("mod ", "tests {"))
            .expect("the test module")];
        let needles = [concat!("self.", "undo()"), concat!("self.", "redo()")];
        let mut seen = Vec::new();
        let mut within = "";
        for line in body.lines() {
            let trimmed = line.trim_start();
            let decl = trimmed
                .strip_prefix("pub(crate) ")
                .or_else(|| trimmed.strip_prefix("pub "))
                .unwrap_or(trimmed);
            if let Some(rest) = decl.strip_prefix("fn ") {
                within = rest.split('(').next().unwrap_or("");
            }
            if needles.iter().any(|n| line.contains(n)) {
                seen.push(within);
            }
        }
        for caller in &seen {
            assert!(
                ["undo_command", "redo_command", "jump_history"].contains(caller),
                "{caller} reaches the history without asking the path tool first"
            );
        }
        assert!(seen.contains(&"undo_command") && seen.contains(&"redo_command"));
        for route in [
            concat!("Action::Undo => self.", "undo_command()"),
            concat!("Action::Redo => self.", "redo_command()"),
        ] {
            assert!(body.contains(route), "the shortcut does not take {route:?}");
        }
        let menu = body
            .find(concat!("if actions.", "undo {"))
            .expect("the menu's undo");
        assert!(
            body[menu..]
                .trim_start_matches(concat!("if actions.", "undo {"))
                .trim_start()
                .starts_with(concat!("self.", "undo_command();")),
            "the menu's Undo does not go through undo_command"
        );
    }

    /// **No float is begun with the Path tool still in hand.** A source scan,
    /// for the reason the one below gives: `UmberApp` cannot be built here. A
    /// paste ends in the transform tool, and changing tool is what settles the
    /// Path tool, so settling after `begin_float` lands a draft under a
    /// standing float. Every function that begins one either settles first or
    /// is `transform_press`, which runs with the transform tool already in
    /// hand.
    #[test]
    fn no_float_is_begun_with_the_path_tool_in_hand() {
        let source = include_str!("app.rs");
        let body = &source[..source
            .find(concat!("mod ", "tests {"))
            .expect("the test module")];
        let begin = concat!("self.", "begin_float(");
        let settle = concat!("self.editor.", "settle_path_tool_noting()");
        let mut within = "";
        let mut settled = false;
        let mut callers = Vec::new();
        for line in body.lines() {
            let trimmed = line.trim_start();
            let decl = trimmed
                .strip_prefix("pub(crate) ")
                .or_else(|| trimmed.strip_prefix("pub "))
                .unwrap_or(trimmed);
            if let Some(rest) = decl.strip_prefix("fn ") {
                within = rest.split('(').next().unwrap_or("");
                settled = false;
            }
            if line.contains(settle) {
                settled = true;
            }
            if line.contains(begin) {
                callers.push(within);
                assert!(
                    settled || within == "transform_press",
                    "{within} begins a float before settling the Path tool"
                );
            }
        }
        assert!(
            callers.contains(&"float_a_clip") && callers.contains(&"transform_press"),
            "the scan found the callers it is about: {callers:?}"
        );
    }

    /// **A trace settles everything in the air before it reads the artwork.**
    /// A source scan, for the reason the one above gives. A stroke's wet
    /// scratch and a float's preview slice both stand in front of a layer, and
    /// a Path tool draft landing after the plan would change the stack the plan
    /// was made against.
    #[test]
    fn a_trace_settles_the_stroke_the_float_and_the_draft_before_reading() {
        let source = include_str!("app.rs");
        let body = &source[..source
            .find(concat!("mod ", "tests {"))
            .expect("the test module")];
        let markers = [
            concat!("self.", "finish_stroke()"),
            concat!("self.", "finish_transform()"),
            concat!("self.editor.", "settle_path_tool_noting()"),
            concat!("self.", "drain_path_layers()"),
            concat!(".export", "_coverage("),
        ];
        let last = markers.len() - 1;
        let mut within = "";
        let mut first: [Option<usize>; 5] = [None; 5];
        for (n, line) in body.lines().enumerate() {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix("fn ") {
                within = rest.split('(').next().unwrap_or("");
            }
            if within != "trace_outline" {
                continue;
            }
            for (i, marker) in markers.iter().enumerate() {
                if line.contains(marker) && first[i].is_none() {
                    first[i] = Some(n);
                }
            }
        }
        let read = first[last].expect("trace_outline reads the coverage");
        for (i, marker) in markers[..last].iter().enumerate() {
            let at = first[i].unwrap_or_else(|| panic!("trace_outline never calls {marker}"));
            assert!(at < read, "trace_outline calls {marker} after reading");
        }
    }

    /// **Every structural edit puts a floating transform down before it
    /// records.**
    ///
    /// A source scan, and it says so rather than pretending to be more. What it
    /// guards is a *call site* on `UmberApp`, which needs an `EventLoopProxy` and
    /// therefore an event loop, so there is no way to drive it here — the same
    /// limit `every_path_that_abandons_a_float_gives_its_layer_back` lives with.
    ///
    /// The rule is `crate::editor::MadeLayer::before`'s. A structural entry
    /// carries a `StackShape` naming every layer in the stack, so one recorded
    /// while a text placement is in the air names the layer that placement made —
    /// and the placement's own entry, recorded at its commit, then sits above it
    /// and takes that layer out first. `LayerStack::restore_shape` refuses the
    /// shape that is left, silently. Settling first is what makes the case
    /// unreachable, and it is what lets the placement record at the commit at all,
    /// which is what makes Escape free.
    ///
    /// The two that were missing were the Layers panel's chevrons and its drag.
    /// The drag reaches `record_move` through `UiActions::reorder_layer` because
    /// settling needs the renderer, so the other two halves of this guard are
    /// that **`panels.rs` and `editor.rs` record nothing** — the two types that
    /// hold an `Editor` and not an `App`, and therefore cannot settle. A critic
    /// added `Editor::sneaky_group` and every test stayed green, which is this
    /// guard's own failure class one file along; `commit_made_layer` is the one
    /// allowed site and is named rather than pattern-matched.
    ///
    /// **What a text scan cannot see, said out loud rather than left implied.**
    /// A settle inside `if false { … }` satisfies it; so does `let h = &mut
    /// ed.history; h.record(…)` in a panel, which is the removed bug spelled
    /// differently. Both were demonstrated. This catches the change somebody
    /// makes on purpose, not one made to get past it.
    ///
    /// Sentinels are built with `concat!` so the scan cannot match its own
    /// source — "a source-text guard must not match its own source", the rule
    /// `try_reserve`'s scan already lives by. Lines are trimmed rather than
    /// sliced on `"\n}\n"`, because `include_str!` hands the file back as it sits
    /// on disk and this repository is checked out with CRLF.
    #[test]
    fn every_structural_edit_settles_a_float_before_it_records() {
        let source = include_str!("app.rs");
        let settle = concat!("self.finish_", "transform();");
        // The whole of what `EditBody::Structure` is recorded for. A seventh
        // structural kind means a seventh entry here, which is the point: the
        // failure this guards against is a new one being written without the
        // settling, not the six that exist drifting. A canvas flip is not among
        // them because `EditBody::Flip` carries no shape at all.
        let kinds = [
            concat!("EditKind::", "AddLayer,"),
            concat!("EditKind::", "MoveLayer,"),
            concat!("EditKind::", "DeleteLayer,"),
            concat!("EditKind::", "Group,"),
            concat!("EditKind::", "AddMask,"),
            concat!("EditKind::", "RemoveMask,"),
        ];
        // Only the shipped half of each file: the tests build histories by hand
        // and are not edits anybody makes.
        let shipped = |text: &'static str| {
            text.split(concat!("#[cfg(", "test)]"))
                .next()
                .expect("a first half")
        };

        let mut seen = 0;
        // **Bounded to `impl UmberApp`, and that is not tidiness.** `open` used
        // to be set by any method indented four and never cleared, so a record
        // in a free function at indent zero was blamed on whichever method had
        // been seen last - a critic got a failure naming `merged`, four hundred
        // lines away. Worse, it *passed* as soon as any later indent-4 method
        // happened to contain the sentinel. Anything outside the impl is now a
        // failure that says so.
        let mut in_app = false;
        let mut open: Option<(&str, bool)> = None;
        for line in shipped(source).lines() {
            let trimmed = line.trim_start();
            let indent = line.len() - trimmed.len();
            // A *blank* line is column zero too, and reading one as leaving the
            // impl is how the first draft of this failed on its own source.
            if indent == 0 && !trimmed.is_empty() && !trimmed.starts_with("//") {
                in_app = trimmed.starts_with(concat!("impl Umber", "App {"));
                open = None;
            }
            // A method of `impl UmberApp`, which this file indents by four.
            if in_app
                && indent == 4
                && (trimmed.starts_with("fn ") || trimmed.starts_with("pub fn "))
            {
                open = Some((trimmed, false));
            }
            if trimmed.starts_with("//") {
                continue;
            }
            if let Some((_, settled)) = open.as_mut()
                && trimmed.contains(settle)
            {
                *settled = true;
            }
            if !kinds.iter().any(|k| trimmed.contains(k)) {
                continue;
            }
            let Some((name, settled)) = open else {
                panic!(
                    "a structural entry is recorded outside `impl UmberApp`, where \
                     nothing can put a float down first: {trimmed}"
                );
            };
            seen += 1;
            assert!(
                settled,
                "`{name}` records a structural entry without putting a float down \
                 first. A shape recorded while a text placement is in the air names \
                 the layer that placement made, and the placement's own entry then \
                 undoes above it and takes that layer out - leaving a shape \
                 `restore_shape` refuses. See `crate::editor::MadeLayer::before`."
            );
        }
        assert_eq!(
            seen, 6,
            "the number of structural records in this file moved. They are \
             `add_layer`, `record_move`, `delete_entries`, `group_layers`, \
             `add_mask` and `remove_mask`; a seventh has to settle a float too, \
             and a missing one means this scan is no longer looking at them."
        );

        // The other two halves: a type holding the `Editor` and not the `App`
        // cannot settle a float, so it may not record. The Layers panel's drag
        // used to; it hands the move to `UiActions::reorder_layer` now.
        // `Editor::commit_made_layer` is the single exception, and it is
        // exempted by name because it runs from `finish_transform`, where the
        // commit is what is happening.
        let record = concat!("history", ".record(");
        // `apply_path_plan` is the second, and it has two callers.
        // `App::carry_out_path_plan` is reached only from the two commands
        // that put the float down and finish the stroke before they plan
        // anything. `Editor::carry_out` is the Path tool's, and so is
        // `apply_path_edit`, the third: neither can meet a float, because a
        // float exists only with the transform tool in hand and the Path tool
        // is settled (`Editor::set_tool`) before the tool can change, so no
        // draft and no pick is left for a commit to come from while one
        // stands. `carry_out` asserts it in debug builds. A shape recorded
        // there therefore never names a layer a placement holds in the air.
        let allowed = [
            concat!("fn commit_made_", "layer"),
            concat!("fn apply_path_", "plan"),
            concat!("fn apply_path_", "edit"),
        ];
        for (what, text) in [
            ("panels.rs", shipped(include_str!("panels.rs"))),
            ("editor.rs", shipped(include_str!("editor.rs"))),
        ] {
            let mut owner = "";
            for line in text.lines() {
                let trimmed = line.trim_start();
                let indent = line.len() - trimmed.len();
                if (indent == 0 || indent == 4)
                    && (trimmed.starts_with("fn ") || trimmed.starts_with("pub fn "))
                {
                    owner = trimmed;
                }
                if trimmed.starts_with("//") || !trimmed.contains(record) {
                    continue;
                }
                assert!(
                    // `contains`, because the allowed one is `pub fn`.
                    allowed.iter().any(|name| owner.contains(name)),
                    "`{what}` records a history entry in `{owner}`: {trimmed}. \
                     Neither of these files can put a float down first, so what \
                     they want recorded goes through `UiActions` and `App` does it."
                );
            }
        }
    }

    /// **Every path that takes a float gives back the layer a placement made.**
    ///
    /// A source scan, and it says so rather than pretending to be more. The
    /// thing it guards is a *call site* on `UmberApp`, which needs an
    /// `EventLoopProxy` and therefore an event loop, so there is no way to drive
    /// it here; a critic deleted all three calls and the whole suite stayed
    /// green. `Editor::unmake_layer` itself is guarded properly, in `editor.rs`,
    /// and what is missing is only that somebody calls it.
    ///
    /// The rule is `Floating::made`'s: a float carries the claim on its layer, so
    /// anything that takes the float and does not commit it owes the layer back.
    /// There are exactly two such places and the scan names them, so a fourth
    /// is a failure here rather than an empty layer nobody can account for.
    ///
    /// The sentinel is built with `concat!` because a scan that matches its own
    /// source is one that stops at this test and reads as complete - "a
    /// source-text guard must not match its own source", the rule `try_reserve`'s
    /// scan already lives by.
    #[test]
    fn every_path_that_abandons_a_float_gives_its_layer_back() {
        let source = include_str!("app.rs");
        let call = concat!("editor.", "unmake_layer(");
        // Comments and rustdoc reference the function by name, and this file
        // argues about it at length; only lines that actually call it count.
        let calls = source
            .lines()
            .filter(|l| {
                let t = l.trim_start();
                !t.starts_with("//") && !t.starts_with("///") && t.contains(call)
            })
            .count();
        assert_eq!(
            calls, 4,
            "the number of places that give a placement's layer back moved. \
             They are: `finish_transform`'s `nowhere` gate, `cancel_transform`, \
             and `place_text`'s two arms - the float it was refused \
             and the one `begin_float` cannot have failed to install. Adding a \
             path that takes `Editor::float` without committing means adding a \
             call and this count; losing one means an empty layer left in \
             somebody's stack."
        );
        for owner in [
            concat!("fn finish_", "transform"),
            concat!("fn cancel_", "transform"),
            concat!("fn place_", "text"),
        ] {
            assert!(
                source.contains(owner),
                "{owner} is gone, so the count above is about something else"
            );
        }
    }
    use super::*;

    /// **What spending a flip entry on a mirror that did not happen costs the
    /// picture**, measured rather than argued.
    ///
    /// **Most of this is documentation by execution rather than a guard, and
    /// saying which is the honest move.** A critic put it plainly: delete
    /// `settle_step`, `undo_gate`, `redo_gate` and `StepGate` and every line
    /// down to the last block still passes, because those lines drive
    /// `CanvasRenderer::flip_layers`, `swap_patch` and `History` directly and
    /// touch none of the code under review. What they buy is the *premise* —
    /// that the two orders are not interchangeable, and that the damage is a
    /// real permutation of somebody's picture rather than an argument — which
    /// is the thing a guard on the gate alone can only assert. The closing
    /// block is what would fail on a change, and it earns its place by asking
    /// the gate over a stack of **two** entries, which every case in
    /// `editor::tests::a_lock_refuses_a_step_over_a_flip_and_over_nothing_else`
    /// was blind to until a critic said so.
    ///
    /// The sequence is the artist's. Paint an asymmetric picture, paint over a
    /// strip of it and record the patch that undoes that, flip the canvas and
    /// record the flip. Then step back twice, two ways:
    ///
    /// * **The right way** — mirror, then apply the patch — restores the
    ///   original picture byte for byte.
    /// * **The way the defect took** — spend the flip entry without mirroring,
    ///   then apply the patch — writes the pre-flip rectangle into a canvas
    ///   still in the post-flip orientation, and the picture that comes back is
    ///   neither the original nor anything the artist ever saw.
    ///
    /// **Byte-exact assertions are legitimate here**, against CLAUDE.md's rule
    /// that a pixel through a shader may not promise a byte: nothing here is
    /// antialiased or blended. `flip.wgsl` is an integer `textureLoad`
    /// permutation through non-sRGB views with `blend: None`, and `swap_patch`
    /// is a readback and a `write_layer_rect`. Both hold on hardware and on the
    /// software rasteriser.
    ///
    /// **The history is asserted beside the pixels**, because the damage is a
    /// disagreement between the two and the first press looks like a no-op:
    /// after the refused step the position must not have moved. That half is
    /// what a pixel-only guard would miss entirely.
    ///
    /// Skips rather than fails with no adapter, and holds `gputest::lock` for
    /// its whole length — see `crate::gputest`.
    #[test]
    fn a_flip_entry_spent_without_its_mirror_writes_the_next_patch_back_wrong() {
        use umber_core::{Edit, EditBody, EditKind, FlipAxis};
        use umber_render::CanvasRenderer;

        let Some((gpu, _serial)) = crate::gputest::lock() else {
            eprintln!("no GPU adapter available; skipping");
            return;
        };

        // Wide rather than square, so a transposed permutation cannot pass by
        // shape — CLAUDE.md records squareness hiding a transposed page-table
        // unpack twice. **It does not cover the axis**: the mirror is applied
        // twice on the restoring route and V∘V is the identity exactly as H∘H
        // is, so a `flip.wgsl` that mirrored the wrong way round would pass
        // here. That is `umber-render`'s
        // `a_flip_mirrors_the_canvas_and_flipping_twice_restores_it_exactly`,
        // and it is said out loud because the sentence this replaced invited
        // the reader to think otherwise.
        let size = UVec2::new(8, 4);
        let whole = PixelRect {
            x: 0,
            y: 0,
            width: size.x,
            height: size.y,
        };
        // The rectangle the second edit covers. **Off the origin on both axes,
        // and off it by different amounts**, which the first draft was not: it
        // sat at (0, 0), where a `swap_patch` ignoring `piece.rect`'s offset
        // writes in exactly the right place and the comment claiming otherwise
        // was simply false. That is the origin-anchored fixture CLAUDE.md
        // records as having hidden real bugs twice, and a critic found it here.
        // Width and height differ too, so a transposed rectangle cannot pass by
        // shape either.
        let patched = PixelRect {
            x: 1,
            y: 2,
            width: 3,
            height: 1,
        };

        let stack = umber_core::LayerStack::new();
        let slot = stack.layers()[0]
            .slot()
            .expect("a fresh layer holds a slot");

        let build = |gpu: &umber_render::Gpu| {
            let mut canvas = CanvasRenderer::new(
                &gpu.device,
                &gpu.queue,
                size,
                wgpu::TextureFormat::Rgba8Unorm,
                stack.slot_capacity_needed(),
            );
            canvas.clear_all_layers(&gpu.queue);
            canvas
        };

        // An opaque picture whose every column is a different red, so a
        // left-to-right mirror moves every pixel and a wrong rectangle is
        // visible in one byte.
        let original: Vec<u8> = (0..whole.area())
            .flat_map(|i| {
                let x = (i % u64::from(size.x)) as u8;
                let y = (i / u64::from(size.x)) as u8;
                [20 + x * 25, 60 + y * 40, 200, 255]
            })
            .collect();
        // What the second edit paints over that rectangle: flat, and unlike
        // anything in `original`.
        let over: Vec<u8> = std::iter::repeat_n([9u8, 9, 9, 255], patched.area() as usize)
            .flatten()
            .collect();

        // --- the artist's session, up to the flip -------------------------
        let mut canvas = build(gpu);
        canvas.write_layer_rect(&gpu.device, &gpu.queue, slot, whole, &original);

        // The patch a commit captures: the pixels the second edit replaces.
        let before_patch = canvas.read_layer_rect(&gpu.device, &gpu.queue, slot, patched);
        canvas.write_layer_rect(&gpu.device, &gpu.queue, slot, patched, &over);

        canvas
            .flip_layers(&gpu.device, &gpu.queue, &[slot], FlipAxis::Horizontal)
            .expect("a flip on a device with room for it");
        let flipped = canvas.read_layer_rect(&gpu.device, &gpu.queue, slot, whole);
        assert_ne!(flipped, original, "the fixture's flip moved nothing");

        // `History` is deliberately not `Clone` — it owns the slot claims of
        // parked layers — so the session's two entries are built afresh for
        // each of the three things below that spends them.
        let session = || {
            let mut history = umber_core::History::default();
            history.record(Edit::new(
                EditKind::Paint,
                umber_core::PixelPatch::new(patched, slot, before_patch.clone()),
            ));
            history.record(Edit::new(EditKind::FlipHorizontal, EditBody::Flip));
            history
        };

        // --- the right way: mirror, then apply the patch -------------------
        let mut right = session();
        let flip_entry = right.take_undo().expect("the flip");
        assert!(flip_entry.kind.flip_axis().is_some());
        canvas
            .flip_layers(&gpu.device, &gpu.queue, &[slot], FlipAxis::Horizontal)
            .expect("a flip on a device with room for it");
        let paint_entry = right.take_undo().expect("the paint");
        let EditBody::Pixels(patch) = paint_entry.body else {
            panic!("the paint entry lost its patch");
        };
        let _ = swap_patch(&mut canvas, gpu, &patch);
        let restored = canvas.read_layer_rect(&gpu.device, &gpu.queue, slot, whole);
        assert_eq!(
            restored, original,
            "stepping back over the flip and then the stroke did not restore the picture"
        );

        // --- the way the defect took: spend the flip, mirror nothing -------
        let mut canvas = build(gpu);
        canvas.write_layer_rect(&gpu.device, &gpu.queue, slot, whole, &flipped);
        let mut wrong = session();
        let _flip_entry = wrong.take_undo().expect("the flip");
        // No `flip_layers` here: that is exactly the discarded refusal.
        let paint_entry = wrong.take_undo().expect("the paint");
        let EditBody::Pixels(patch) = paint_entry.body else {
            panic!("the paint entry lost its patch");
        };
        let _ = swap_patch(&mut canvas, gpu, &patch);
        let damaged = canvas.read_layer_rect(&gpu.device, &gpu.queue, slot, whole);
        assert_ne!(
            damaged, original,
            "spending the flip entry without mirroring happened to restore the \
             picture, so this fixture cannot see the defect at all"
        );
        assert_ne!(
            damaged, flipped,
            "the bad patch wrote nothing; the fixture's rectangle is not being reached"
        );

        // --- and what the gate answers over this very history --------------
        //
        // Two entries, the flip on top, which is what the cases in
        // `a_lock_refuses_a_step_over_a_flip_and_over_nothing_else` could not
        // be until a critic pointed out that every one of them held a stack of
        // one: `History::next_undo` reading `first()` rather than `last()`
        // reproduces the original defect exactly and was caught by nothing.
        // It is asked here as well as there because this is the only place the
        // stack is built by the same operations the artist performs.
        //
        // **There is deliberately no assertion that the position did not
        // move.** `undo_gate` takes `&self`, so the borrow checker has already
        // proved it, and an assertion the compiler proves is one that reads as
        // coverage and provides none. The first draft of this test carried one.
        let mut ed = crate::editor::Editor::default();
        ed.history = session();
        ed.layers.active_mut().locked = true;
        assert_eq!(
            ed.undo_gate(),
            crate::editor::StepGate::FlipRefused(FlipRefusal::Locked),
            "a locked layer must refuse the step over the flip"
        );
        ed.layers.active_mut().locked = false;
        assert_eq!(
            ed.undo_gate(),
            crate::editor::StepGate::SettleForFlip,
            "with nothing locked the same flip must be steppable"
        );
    }

    /// **A Save reads each layer out of its own slice, one at a time.**
    ///
    /// `SaveSource` is the only part of the save path with no other cover at
    /// all: `save_document` needs an `EventLoopProxy` and cannot be driven
    /// headlessly, and the autosave's equivalent is a different type over a
    /// different mapping. What it can get wrong is the thing this asks about —
    /// the *index*. A stack is numbered bottom-first, an archive top-first, and
    /// a slot is neither; `SaveSource` carries slots gathered from one
    /// `stack.iter()` and is asked in stack positions, so an off-by-one or a
    /// reversal there would write somebody's picture with its layers swapped
    /// and every other guard in the crate would pass.
    ///
    /// Each layer is painted a colour of its own and the file is read back
    /// through Umber's own reader. Deliberately opaque and flat: what is being
    /// checked is which pixels landed on which layer, and an antialiased edge
    /// would put a tolerance between the question and the answer.
    ///
    /// Skips rather than fails with no adapter, and holds `gputest::lock` for
    /// its whole length — see `crate::gputest`.
    #[test]
    fn an_explicit_save_reads_each_layer_out_of_its_own_slice() {
        use umber_core::docformat::Canvases;
        use umber_render::CanvasRenderer;

        let Some((gpu, _serial)) = crate::gputest::lock() else {
            eprintln!("no GPU adapter available; skipping");
            return;
        };

        let size = UVec2::new(8, 8);
        let rect = PixelRect {
            x: 0,
            y: 0,
            width: size.x,
            height: size.y,
        };
        let mut stack = umber_core::LayerStack::new();
        stack.add().expect("a second layer");
        stack.add().expect("a third");
        // A mask on the middle layer, so the mask index is asked about a layer
        // that is neither the first nor the last one — the two positions an
        // off-by-one is likeliest to still get right.
        stack.add_mask(1).expect("a mask");

        let mut canvas = CanvasRenderer::new(
            &gpu.device,
            &gpu.queue,
            size,
            wgpu::TextureFormat::Rgba8Unorm,
            stack.slot_capacity_needed(),
        );
        let encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        canvas.clear_all_layers(&gpu.queue);
        gpu.queue.submit(Some(encoder.finish()));

        // One flat opaque colour per layer, keyed to its stack position rather
        // than to its slot, so the assertion below reads as "layer 2 is green"
        // and not as "slot 2 is green".
        let colour = |at: usize| [(at as u8 + 1) * 60, 20, 200 - (at as u8) * 60, 255];
        for at in 0..stack.len() {
            let slot = stack.layers()[at].slot().expect("no folders here");
            let fill: Vec<u8> = colour(at)
                .iter()
                .copied()
                .cycle()
                .take((rect.area() * 4) as usize)
                .collect();
            canvas.write_layer_rect(&gpu.device, &gpu.queue, slot, rect, &fill);
        }

        let layers: Vec<SaveLayer<'_>> = stack
            .layers()
            .iter()
            .map(|layer| {
                save_layer(
                    layer,
                    Canvas::Deferred,
                    layer.mask().map(|_| Canvas::Deferred),
                )
            })
            .collect();
        let mut source = SaveSource {
            canvas: &canvas,
            gpu,
            rect,
            slots: stack.layers().iter().map(umber_core::Layer::slot).collect(),
            masks: stack.layers().iter().map(umber_core::Layer::mask).collect(),
            // No effects and no float, so an empty draw list gives a
            // transparent `mergedimage.png` of the right size. What the preview
            // holds is `export_rgba`'s business and is covered where that lives.
            merged_draws: Vec::new(),
        };
        // A folder holds no slice, and the archive never asks about one — but
        // if it ever did, the answer has to be a refusal rather than an empty
        // layer, and nothing else drives that arm.
        assert!(
            SaveSource {
                canvas: &canvas,
                gpu,
                rect,
                slots: vec![None],
                masks: vec![None],
                merged_draws: Vec::new(),
            }
            .layer(0)
            .is_err(),
            "a slot the stack does not hold was read as blank pixels"
        );

        let dir = std::env::temp_dir().join(format!("umber-save-source-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("stack.ora");
        docformat::save_from(
            &path,
            &SaveDocument {
                size,
                layers: &layers,
                active: 0,
                background: umber_core::Background::Transparent,
                dpi: 72.0,
                marks: None,
                merged: Canvas::Deferred,
                history: None,
            },
            &mut source,
        )
        .expect("save");

        let back = umber_core::docimport::import(&path).expect("reopen");
        assert_eq!(back.layers.len(), stack.len(), "the stack changed length");
        for (at, layer) in back.layers.iter().enumerate() {
            // **One piece at the origin**, because these layers are solid and
            // `docformat::trim` therefore writes each at its full size. Read
            // off the piece rather than a canvas: `ImportedLayer::pixels` is a
            // sequence of rectangles now, and `docimport`'s assembler is
            // test-only inside its own crate. Asserting the rectangle as well
            // as the bytes is what keeps this a check on the *picture* — a
            // layer that came back at the wrong offset would otherwise pass on
            // its first four bytes.
            let piece = &layer.pixels[0];
            assert_eq!(
                (
                    piece.rect.x,
                    piece.rect.y,
                    piece.rect.width,
                    piece.rect.height
                ),
                (0, 0, size.x, size.y),
                "layer {at} did not come back covering the canvas"
            );
            assert_eq!(
                piece.bytes[..4],
                colour(at),
                "layer {at} came back holding another layer's pixels"
            );
            assert_eq!(
                layer.mask.is_some(),
                stack.layers()[at].mask().is_some(),
                "layer {at}'s mask moved"
            );
        }

        let _ = std::fs::remove_file(&path);
    }

    /// The behavioural half of the guard below, and the half that was missing.
    ///
    /// That one is textual and catches the `effects:` line being deleted. It is
    /// defeated by `effects: &[]`, which still names the field — and which is
    /// both what this path held before it was wired and what
    /// `..SaveLayer::new(…)` defaults to. Verified by mutation in both
    /// directions: neutering the value fails *this* test and passes that one;
    /// deleting the line fails that one and passes this.
    #[test]
    fn a_save_carries_the_effects_the_layer_holds() {
        let mut stack = umber_core::LayerStack::new();
        assert!(
            stack.set_effect(0, umber_core::Effect::drop_shadow()),
            "the model should accept one effect on a fresh layer"
        );

        let layer = &stack.layers()[0];
        assert_eq!(layer.effects().len(), 1, "precondition: the layer holds it");

        let written = save_layer(layer, Canvas::Held(&[]), None);
        assert_eq!(
            written.effects,
            layer.effects(),
            "a Save must write the effects the layer is holding, not an empty slice",
        );
    }

    /// **A Save writes the record that says the layer is text**, and this is the
    /// behavioural half for exactly the reason the effects one above is.
    ///
    /// The text counterpart of that field was never filled at all: both writers
    /// spread `..SaveLayer::new(…)`, which defaults `text` to `None`, so a
    /// document opened out of an `.ora` carrying `umber-text` was written back
    /// as plain paint — by Save and by the five-minute timer alike, with no
    /// warning, because a record that is not offered is not a record that could
    /// not be written. The text guard beside this one counts the field's
    /// literal text and is defeated by a line that names it and passes `None`,
    /// which is exactly what the default is; this asks the function by value.
    #[test]
    fn a_save_carries_the_text_the_layer_holds() {
        use umber_core::text::{Align, TextBlock};
        use umber_core::textobj::{Placement, TextFace, TextObject};

        let mut stack = umber_core::LayerStack::new();
        let record = TextObject::new(
            TextBlock {
                text: "A caption".into(),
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
                width: 64,
                height: 24,
            }),
        );
        assert!(
            stack.set_text(0, record.clone()),
            "the model should accept a record on a fresh layer"
        );

        let layer = &stack.layers()[0];
        assert!(layer.is_text(), "precondition: the layer holds it");

        let written = save_layer(layer, Canvas::Held(&[]), None);
        assert_eq!(
            written.text,
            Some(&record),
            "a Save must write the record the layer is holding, not None: a text \
             layer would open as text and be saved back as paint",
        );
    }

    /// **Every writer of a `SaveLayer` states its effects and its text, and
    /// this is a text guard on purpose.**
    ///
    /// There are two — Save, here, and the autosave — and both build the
    /// struct with `..SaveLayer::new(…)`, which **defaults** `effects` to
    /// empty and `text` to `None`. So deleting either field from either writer
    /// compiles and passes, and the failure is silent in the worst way: the
    /// document opens with its effects and is written back without them, which
    /// is precisely the open-and-save-loses-it failure `umber-version` 3 was
    /// raised to prevent, reproduced inside the build that raised it and
    /// invisible to the version gate because that gate is `version > VERSION`.
    /// `text` is the same shape one step worse, because losing it needs no
    /// version at all: `umber-text` deliberately did not move `VERSION`, so a
    /// text layer written back as paint is a file every build reads happily and
    /// nothing anywhere reports.
    ///
    /// **What this covers that the behavioural pair does not is *deletion*.**
    /// `a_save_carries_the_effects_the_layer_holds` and
    /// `a_save_carries_the_text_the_layer_holds` ask `save_layer` by value, so
    /// they catch a field neutered to `&[]` or `None` — which a counter of
    /// literal text cannot see, because the line is still there. This catches
    /// the line going away, which they cannot see, because then the default
    /// takes over and there is nothing to look at. Two failures, two guards,
    /// and each says which it is for.
    ///
    /// The autosave's half is checked by *behaviour* —
    /// `the_autosave_writes_the_effects_the_snapshot_was_taken_with` and
    /// `the_autosave_writes_the_text_the_snapshot_was_taken_with` reopen the
    /// file they wrote. Save's cannot be: it reads every layer back off the
    /// GPU first, so exercising it needs a device and a whole document. What
    /// is left is the shape.
    ///
    /// **The file list is hand-written, and a writer in a third file is
    /// invisible to this.** An earlier draft of this comment claimed "a third
    /// one arrives already covered", which is false, and is exactly the claim
    /// CLAUDE.md warns is easier to write than the guard: `include_str!` takes
    /// a literal, so nothing here can discover a file it was not told about.
    /// Adding a writer means adding its file below. What the list *is* total
    /// over is the writers inside each file it names.
    ///
    /// **Wiring one and not the other would be worse than wiring neither**, and
    /// that is why this insists on both at once rather than on Save alone: an
    /// effect surviving or not depending on whether Save or the five-minute
    /// timer last touched the file is not a rule anybody can learn, where
    /// losing them consistently is at least a bug somebody reports.
    ///
    /// **Its reach is uneven and every claim here was run rather than
    /// reasoned.** Three mutations:
    ///
    /// * Delete Save's `effects:` line — **fails**, 1 literal against 0.
    /// * Move Save's construction behind an alias, so `app.rs` no longer holds
    ///   the literal text at all, which is what "extracted into a helper" looks
    ///   like — **fails** on `literals > 0`. A critic predicted this would pass
    ///   and it did, against the version *before* the source was cut at
    ///   `#[cfg(test)]`: the self-reference kept the count at 1 and propped the
    ///   assertion up. Cutting the test off fixed both holes at once.
    /// * Delete the autosave's `effects:` line — **passes**, because
    ///   `autosave.rs` names the field three times outside its tests, on
    ///   `LayerMeta`, in `snapshot` and in `run_task`, so a lower bound of one
    ///   is still met. That writer is covered by *behaviour* instead
    ///   (`the_autosave_writes_the_effects_the_snapshot_was_taken_with` fails
    ///   on it), which is the stronger guard and the reason the weaker one is
    ///   only asked to carry the writer that cannot have one.
    /// * Delete Save's `text:` line — **fails**, 0 against 1. It did not, on
    ///   either of the first two drafts, and both were found by running it
    ///   rather than by reading it. `match_indices("text:")` matches the middle
    ///   of `Context::`, three of which stand in this file outside its tests;
    ///   a word boundary fixed that and left `text::set_through`, which
    ///   `update_text_layer` writes twice; and a boundary on both sides left
    ///   *this doc comment*, which names both fields in backticks several
    ///   times. Three counts of 3 against 1 literal, each looking like a guard.
    ///   Hence the count below, which is where a substring guard's whole reach
    ///   lives, and hence the habit: measure it, do not read it.
    /// * Delete the autosave's `text:` line — **passes**, 2 against 1, for the
    ///   `effects:` reason above and covered the same way, by
    ///   `the_autosave_writes_the_text_the_snapshot_was_taken_with`.
    #[test]
    fn every_writer_of_a_save_layer_states_its_effects_and_its_text() {
        // **Everything from `#[cfg(test)]` on is cut off first, and that is
        // not tidiness.** This test's own body names both strings it counts,
        // and its failure message named one of them — so the first draft read
        // two `SaveLayer {` in this file where there is one, and two
        // `effects:` where there is one, and passed on a coincidence. It did
        // still fail under the mutation, by 1 against 2, which is exactly how
        // a guard that passes for the wrong reason survives review. A text
        // guard has to be told not to read itself.
        // **A field name is counted at a word boundary and outside comments,
        // and both halves are fixes rather than refinements.** Each was
        // measured by running the mutation, and each time the guard passed
        // with the field deleted:
        //
        // * `match_indices("text:")` matches the middle of `Context::`, which
        //   this file writes three times outside its tests. Hence the check on
        //   the character *before* — nothing that could be part of an
        //   identifier or a path — and on the one *after*, which is what tells
        //   the field `text:` from the path `text::set_through`.
        // * A doc comment that *names* the field counts as stating it. This
        //   file's own paragraphs above say "`effects:` line" and "`text:`
        //   line" several times, which put the count back over the bar the
        //   moment somebody wrote down what the guard was for. So the source is
        //   cut at `//` first. That can clip a string holding a `//`, which
        //   only ever lowers a count and therefore only makes this stricter.
        let uncommented = uncommented_source;
        let named = count_named;
        for (file, whole) in [
            ("app.rs", include_str!("app.rs")),
            ("autosave.rs", include_str!("autosave.rs")),
        ] {
            let source = uncommented(whole.split("#[cfg(test)]").next().unwrap_or(whole));
            let source = source.as_str();
            let literals = source.match_indices("SaveLayer {").count();
            assert!(literals > 0, "{file} builds no SaveLayer any more");
            // Both fields, because both default to something a writer that
            // forgot them is indistinguishable from: an empty slice and no
            // record. What is lost differs — an effect changes the picture,
            // where a dropped record leaves every pixel and takes away the
            // ability to set the caption again — and neither is announced.
            for (field, what) in [
                ("effects:", "drops a layer's effects"),
                ("text:", "writes a text layer back as plain paint"),
            ] {
                let stated = named(source, field);
                assert!(
                    stated >= literals,
                    "{file} builds {literals} SaveLayer(s) outside its tests and \
                     names `{field}` {stated} time(s); `..SaveLayer::new` supplies \
                     a default, so the one that does not name it {what} in silence"
                );
            }
        }
    }

    /// `source` with everything from each `//` to the end of its line removed.
    ///
    /// Shared by the two construction-site guards, so the rule for what counts
    /// as a statement of a field is stated once. See the long comment inside
    /// `every_writer_of_a_save_layer_states_its_effects_and_its_text` for why it
    /// is what it is.
    fn uncommented_source(source: &str) -> String {
        source
            .lines()
            .map(|line| line.split("//").next().unwrap_or(line))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// How many times `field` is named as a field in `source`: at a word
    /// boundary, and not as the first half of a path.
    fn count_named(source: &str, field: &str) -> usize {
        source
            .match_indices(field)
            .filter(|(at, _)| {
                let before = source[..*at]
                    .chars()
                    .next_back()
                    .is_none_or(|c| !c.is_alphanumeric() && c != '_' && c != ':');
                let after = source[at + field.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| c != ':');
                before && after
            })
            .count()
    }

    /// **Both writers of a document name `vector:`**, the twin of the guard above
    /// for the field whose absence is the same kind of silent.
    ///
    /// `..SaveLayer::new` writes `None`, so a writer that forgot the field would
    /// write a vector layer back as an ordinary one: every pixel intact, the
    /// paths gone, and nothing anywhere saying so. Both writers were wired in
    /// one change for the reason `text:` was.
    ///
    /// It counts at the same word boundary and outside comments (see the guard
    /// above, which measured both), and **that is its whole reach**: it sees that
    /// a construction site names the field, not that it names it right. The
    /// behavioural half is `an_autosave_writes_the_paths_a_save_does`, and the
    /// save path's is `a_save_layer_carries_the_vector_record_the_layer_holds`.
    ///
    /// Mutated: deleting Save's `vector:` line fails this on 0 against 1.
    /// Deleting the autosave's passes it, `autosave.rs` naming the field on
    /// `LayerMeta` and in `snapshot` as well, and fails the behavioural test.
    #[test]
    fn save_and_the_autosave_both_carry_the_vector_record() {
        for (file, whole) in [
            ("app.rs", include_str!("app.rs")),
            ("autosave.rs", include_str!("autosave.rs")),
        ] {
            let source = uncommented_source(whole.split("#[cfg(test)]").next().unwrap_or(whole));
            let literals = source.match_indices("SaveLayer {").count();
            assert!(literals > 0, "{file} builds no SaveLayer any more");
            let stated = count_named(&source, "vector:");
            assert!(
                stated >= literals,
                "{file} builds {literals} SaveLayer(s) outside its tests and names \
                 `vector:` {stated} time(s); `..SaveLayer::new` supplies `None`, so \
                 the one that does not writes a vector layer back as an ordinary one"
            );
        }
    }

    /// The Save path's own helper hands the layer's record to the writer, which
    /// is the half of the guard above that reads *what* was named.
    #[test]
    fn a_save_layer_carries_the_vector_record_the_layer_holds() {
        let mut stack = umber_core::LayerStack::new();
        let record = vector_record();
        let at = stack
            .add_vector_layer("Paths", record.clone())
            .expect("room");
        let layer = stack.get(at).expect("added");
        let saved = save_layer(layer, umber_core::docformat::Canvas::Deferred, None);
        assert_eq!(saved.vector, Some(&record), "Save dropped the paths");
        let plain = save_layer(
            stack.get(0).expect("the first layer"),
            umber_core::docformat::Canvas::Deferred,
            None,
        );
        assert!(plain.vector.is_none());
    }

    /// A record with something in it, for the tests that need paths to compare.
    fn vector_record() -> umber_core::VectorObject {
        umber_core::VectorObject::empty()
            .appended(vec![umber_core::Path {
                role: umber_core::PathRole::Cut,
                closed: false,
                nodes: vec![
                    umber_core::Node::corner(glam::Vec2::new(5.0, 6.0)),
                    umber_core::Node::corner(glam::Vec2::new(50.0, 60.0)),
                ],
                ink: None,
            }])
            .expect("a small record is legal")
    }

    /// **Undo puts the old record back and redo the new one**, through the same
    /// function `App::reverse`'s vector arm is, with the entry `Edit::vector`
    /// records.
    ///
    /// The slot is what names the layer, so the layer is reordered between the
    /// edit and the undo: a position recorded beside the entry would put the
    /// paths on whichever layer had moved into that row.
    #[test]
    fn undoing_a_path_edit_puts_the_old_record_back_and_redo_the_new() {
        let mut ed = Editor::default();
        let old = vector_record();
        let at = ed
            .layers
            .add_vector_layer("Paths", old.clone())
            .expect("room");
        let slot = ed.layers.get(at).and_then(umber_core::Layer::slot).unwrap();
        // The edit: a longer record replaces the old one, and the entry holds
        // what was there.
        let new = old
            .appended(vec![umber_core::Path {
                role: umber_core::PathRole::Plot,
                closed: true,
                nodes: vec![
                    umber_core::Node::corner(glam::Vec2::new(1.0, 2.0)),
                    umber_core::Node::corner(glam::Vec2::new(3.0, 4.0)),
                ],
                ink: None,
            }])
            .expect("legal");
        let was = ed
            .layers
            .set_vector(at, new.clone())
            .expect("allowed")
            .expect("it held one");
        ed.history.record(Edit::vector(
            slot,
            Some(was),
            Some(umber_core::Timestamp::from_unix_millis(1)),
        ));
        assert!(ed.layers.reorder(at, 0), "moved beneath the plain layer");

        // Undo, as `App::undo` does it.
        let edit = ed.history.take_undo().expect("recorded");
        assert_eq!(edit.kind, EditKind::Paths);
        let inverse = reverse_vector_for_test(&mut ed, edit.body).expect("found by slot");
        ed.history
            .push_redo(Edit::made_at(edit.kind, edit.at, inverse));
        assert_eq!(ed.layers.vector_at(0), Some(&old), "undo did not restore");

        // Redo, as `App::redo` does it.
        let edit = ed.history.take_redo().expect("pushed");
        let inverse = reverse_vector_for_test(&mut ed, edit.body).expect("found by slot");
        ed.history
            .push_undo(Edit::made_at(edit.kind, edit.at, inverse));
        assert_eq!(ed.layers.vector_at(0), Some(&new), "redo did not reapply");
    }

    /// Drives `reverse_vector` with a body the way `App::reverse` hands it one.
    fn reverse_vector_for_test(ed: &mut Editor, body: EditBody) -> Result<EditBody, EditBody> {
        match body {
            EditBody::Vector { slot, was } => reverse_vector(&mut ed.layers, slot, was),
            EditBody::Pixels(_)
            | EditBody::Structure(_)
            | EditBody::Flip
            | EditBody::Text { .. } => panic!("not a vector entry"),
        }
    }

    /// A step that cannot find the layer loses nothing: the record comes back in
    /// the `Err`, which is what lets the entry return to the stack it left.
    #[test]
    fn a_refused_path_undo_hands_the_record_back() {
        let mut layers = umber_core::LayerStack::new();
        let record = Box::new(vector_record());
        match reverse_vector(&mut layers, 999, Some(record.clone())) {
            Err(EditBody::Vector { slot, was }) => {
                assert_eq!(slot, 999);
                assert_eq!(was, Some(record));
            }
            Ok(_) | Err(_) => panic!("a missing slot was carried out or lost the record"),
        }
    }

    /// **What a cut says on a vector layer is `CUT_VECTOR_LINE`**, the sentence
    /// `cut_selection` raises, and a lift says its own and a paste its own.
    ///
    /// Through the functions the commands call, because `UmberApp` cannot be
    /// built in a test.
    #[test]
    fn the_notice_a_refused_cut_lift_and_paste_raise_for_a_vector_layer_is_the_const() {
        let cut = cut_refusal(EditRefusal::Vector).expect("a cut says so");
        assert_eq!(cut.lines, vec![CUT_VECTOR_LINE.to_string()]);
        let paste = float_refusal_notice(EditRefusal::Vector, true).expect("a paste says so");
        assert_eq!(paste.lines, vec![PASTE_VECTOR_LINE.to_string()]);
        let lift = float_refusal_notice(EditRefusal::Vector, false).expect("a lift says so");
        assert_eq!(
            lift.lines,
            vec!["This is a vector layer. There is nothing here to move yet.".to_string()]
        );
        // The three differ: a notice that says "pasted" over a lift is wrong.
        assert_ne!(cut.lines, paste.lines);
        assert_ne!(lift.lines, paste.lines);
        for line in [&cut.lines[0], &lift.lines[0], &paste.lines[0]] {
            assert!(!line.contains('\u{2014}'), "{line:?}");
            assert!(!line.contains("  "), "{line:?}");
        }
    }

    /// **No sentence a refusal can raise has a run of spaces or a stray edge
    /// space.** Extracting `cut_refusal` lost the `\` line continuations once
    /// and padded two existing notices with fourteen spaces each; this walks
    /// every refusal through every function that words one, so a lost
    /// continuation anywhere in them fails here rather than on a screen.
    #[test]
    fn no_refusal_sentence_has_a_run_of_spaces() {
        let mut sentences: Vec<(String, String)> = Vec::new();
        for why in EditRefusal::ALL {
            let at = |who: &str| format!("{who} {why:?}");
            for (who, notice) in [
                ("cut", cut_refusal(why)),
                ("paste", Some(paste_refusal(why))),
                ("paste float", float_refusal_notice(why, true)),
                ("lift", float_refusal_notice(why, false)),
            ] {
                if let Some(notice) = notice {
                    sentences.push((at(who), notice.title));
                    for line in notice.lines {
                        sentences.push((at(who), line));
                    }
                }
            }
        }
        for tip in [
            crate::editor::CLEAR_VECTOR_TIP,
            "Unlock the layer to clear it.",
            crate::editor::VECTOR_LOST_ON_RESIZE_LINE,
            crate::editor::VECTOR_LOST_ON_FLIP_LINE,
            crate::editor::FLIP_NEWER_PATHS,
            crate::editor::RESIZE_NEWER_PATHS,
            crate::textpanel::PLACE_VECTOR_TIP,
        ] {
            sentences.push(("clear".to_string(), tip.to_string()));
        }
        for why in [FlipRefusal::Locked, FlipRefusal::NewerPaths] {
            for notice in [
                flip_refusal_notice(why),
                flip_step_refusal("undone", why),
                flip_step_refusal("put back", why),
            ] {
                sentences.push((format!("flip {why:?}"), notice.title));
                for line in notice.lines {
                    sentences.push((format!("flip {why:?}"), line));
                }
            }
        }
        let slice = no_slice_left();
        sentences.push(("no slice".to_string(), slice.title));
        sentences.extend(slice.lines.into_iter().map(|l| ("no slice".to_string(), l)));
        let resize = resize_refusal_notice();
        sentences.push(("resize".to_string(), resize.title));
        sentences.extend(resize.lines.into_iter().map(|l| ("resize".to_string(), l)));
        // And the one the real stack produces, so the list above cannot drift
        // from what the function answers.
        let mut stack = umber_core::LayerStack::new();
        stack.add_vector_layer("P", vector_record()).expect("room");
        let said = crate::editor::clear_layer_refusal(&stack).expect("refused");
        sentences.push(("clear live".to_string(), said.to_string()));
        for (who, text) in sentences {
            assert!(!text.contains("  "), "{who}: a run of spaces in {text:?}");
            assert_eq!(text.trim(), text, "{who}: edge space in {text:?}");
            assert!(!text.is_empty(), "{who}: empty");
        }
    }

    /// **A record from a newer Umber refuses a flip and a resize, and the
    /// sentences say so.** The editor's readings are driven over a real stack,
    /// so a stack that holds such a record and one that does not disagree; the
    /// notices are the ones the commands raise.
    #[test]
    fn paths_from_a_newer_umber_refuse_a_flip_and_a_resize_with_a_sentence() {
        let mut ed = crate::editor::Editor::default();
        let bigger = glam::UVec2::new(ed.doc.size.x + 1, ed.doc.size.y);
        assert_eq!(ed.flip_refusal(), None);
        assert!(!ed.resize_refused(bigger));
        ed.layers
            .add_vector_layer("Newer", umber_core::VectorObject::Opaque(b"{}".to_vec()))
            .expect("room");
        assert_eq!(ed.flip_refusal(), Some(FlipRefusal::NewerPaths));
        assert!(ed.resize_refused(bigger));
        assert!(
            !ed.resize_refused(ed.doc.size),
            "a change that keeps the size moves nothing and is not refused"
        );
        ed.history.record(umber_core::Edit::new(
            umber_core::EditKind::FlipHorizontal,
            umber_core::EditBody::Flip,
        ));
        assert_eq!(
            ed.undo_gate(),
            StepGate::FlipRefused(FlipRefusal::NewerPaths),
            "the undo of a flip is a flip"
        );
        // A lock is named first, because it is the one the artist can take off.
        ed.layers.active_mut().locked = true;
        assert_eq!(ed.flip_refusal(), Some(FlipRefusal::Locked));

        let flip = flip_refusal_notice(FlipRefusal::NewerPaths);
        assert_eq!(flip.lines, vec![editor::FLIP_NEWER_PATHS.to_string()]);
        assert!(flip.lines[0].contains("Flipping the canvas"));
        let resize = resize_refusal_notice();
        assert_eq!(resize.lines, vec![editor::RESIZE_NEWER_PATHS.to_string()]);
        assert!(resize.lines[0].contains("Resizing the canvas"));
        let step = flip_step_refusal("undone", FlipRefusal::NewerPaths);
        assert!(step.lines[0].starts_with("That step was not undone."));
        assert!(step.lines[0].ends_with(editor::FLIP_NEWER_PATHS));
    }

    /// **A lift's notice is said once**, and re-armed by a change of layer, of
    /// tool or of document, including a change and back that no press saw.
    #[test]
    fn a_lift_notice_is_said_once_until_what_is_in_hand_changes() {
        let doc = crate::session::DocId::for_test(1);
        let key = |layer: u32, tool: Tool| LiftKey {
            document: doc,
            layer: Some(layer),
            tool,
        };
        let here = key(7, Tool::Transform);
        let mut latch = LiftNotice::default();
        assert!(latch.due(here), "the first press says so");
        assert!(!latch.due(here), "the second does not");
        latch.observe(here);
        assert!(
            !latch.due(here),
            "a frame with nothing changed re-arms nothing"
        );

        latch.observe(key(8, Tool::Transform));
        latch.observe(here);
        assert!(latch.due(here), "another layer and back re-arms it");

        latch.observe(key(7, Tool::Brush));
        assert!(latch.due(here), "so does another tool");

        latch.observe(LiftKey {
            document: crate::session::DocId::for_test(2),
            ..here
        });
        assert!(latch.due(here), "and another document");
    }

    /// A press with the transform tool on every other refusal stays silent, as
    /// it always did, and a cut on a folder or no layer does too. The pen going
    /// down is not a dialog.
    #[test]
    fn only_a_vector_layer_makes_a_lift_speak() {
        for why in EditRefusal::ALL {
            let said = float_refusal_notice(why, false).is_some();
            assert_eq!(said, why == EditRefusal::Vector, "{why:?}");
        }
        assert!(cut_refusal(EditRefusal::Folder).is_none());
        assert!(cut_refusal(EditRefusal::Missing).is_none());
        assert!(cut_refusal(EditRefusal::Locked).is_some());
        assert!(cut_refusal(EditRefusal::Text).is_some());
    }

    /// The box a refused Ctrl+Z or Ctrl+Y raises says what did not happen, in
    /// the right direction, and names the way out.
    ///
    /// The remedy clause is the load-bearing one. A control disabled with a
    /// tooltip can leave the reason implicit because the artist is already
    /// pointing at it; a box raised by a keystroke arrives with no context at
    /// all, and "a layer is locked" alone leaves somebody hunting a stack for
    /// which one and never learning that unlocking it is what would let the
    /// undo through. The Layers panel is named because that is where the
    /// control is.
    ///
    /// The two directions must not say the same thing: "undone" over a redo is
    /// the kind of wrong that makes an artist doubt what they just pressed.
    ///
    /// **It says "That step was not", and refusing "Nothing was" is the point
    /// of the assertion rather than a spelling preference.** `jump_history`
    /// walks single steps and stops at the first refusal, so a click on a
    /// History row below a flip genuinely undoes the strokes above it and
    /// *then* raises this. A critic found the first draft claiming nothing had
    /// happened over a canvas two strokes lighter, and found this guard pinning
    /// that claim in place. The prohibition is asserted, not just the
    /// replacement, because the tempting repair is to put the old phrasing back
    /// on the keyboard path alone and have two sentences to keep in step.
    #[test]
    fn a_refused_history_step_says_what_did_not_happen_and_how_to_let_it() {
        let undone = flip_step_refusal("undone", FlipRefusal::Locked);
        let put_back = flip_step_refusal("put back", FlipRefusal::Locked);
        for (at, notice) in [("undo", &undone), ("redo", &put_back)] {
            assert_eq!(notice.lines.len(), 1, "{at}");
            let line = &notice.lines[0];
            assert!(!notice.title.is_empty(), "{at} has no title");
            assert!(line.ends_with('.'), "{at} is not a sentence: {line:?}");
            // No em-dash in anything the interface draws.
            assert!(!line.contains('—'), "{at} carries an em-dash: {line:?}");
            assert!(
                line.contains("canvas flip"),
                "{at} does not name what refused: {line:?}"
            );
            assert!(
                line.contains("Layers panel"),
                "{at} names no way out: {line:?}"
            );
            assert!(
                !line.contains("Nothing was"),
                "{at} claims nothing happened, which is false after a partial \
                 jump through the History module: {line:?}"
            );
        }
        assert!(
            undone.lines[0].contains("That step was not undone"),
            "{:?}",
            undone.lines
        );
        assert!(
            put_back.lines[0].contains("That step was not put back"),
            "{:?}",
            put_back.lines
        );
        assert_ne!(
            undone.lines[0], put_back.lines[0],
            "the two directions say the same thing"
        );
    }

    /// **Every reason a paste can be refused has a finished sentence**, and the
    /// one that had none until now is the text layer's.
    ///
    /// `paste_refusal`'s wildcard-free match is what forces a sentence to exist;
    /// this checks it is a sentence rather than a code, and that it does not
    /// merely repeat the sentence beside it — four refusals sending somebody
    /// four different places is the whole of what the enum bought over a
    /// boolean.
    ///
    /// **What no test here can reach is `begin_float` calling it.** `UmberApp`
    /// is built around an `EventLoopProxy`, so it cannot be constructed without
    /// an event loop and the gate cannot be driven headlessly. The reading it
    /// takes is `LayerStack::active_refusal`, which is checked below and in
    /// `umber-core`; that the gate is *asked* is not covered.
    #[test]
    fn every_reason_a_paste_is_refused_has_a_finished_sentence() {
        for line in [CUT_VECTOR_LINE, PASTE_VECTOR_LINE] {
            assert!(!line.contains("  "), "a run of spaces: {line:?}");
        }
        assert!(paste_refusal(EditRefusal::Vector).lines[0] == PASTE_VECTOR_LINE);
        let mut said: Vec<String> = Vec::new();
        for why in EditRefusal::ALL {
            let notice = paste_refusal(why);
            let at = format!("{why:?}");
            assert!(!notice.title.is_empty(), "{at} has no title");
            assert_eq!(notice.lines.len(), 1, "{at}");
            let line = &notice.lines[0];
            assert!(line.ends_with('.'), "{at} is not a sentence: {line:?}");
            assert!(line.len() > 20, "{at} is a code, not a sentence: {line:?}");
            // No em-dash in anything the interface draws.
            assert!(!line.contains('—'), "{at} carries an em-dash: {line:?}");
            // It says what did not happen, which is the thing an artist who
            // pressed Ctrl+V and saw nothing needs first.
            assert!(
                line.contains("Nothing was pasted"),
                "{at} does not say what did not happen: {line:?}"
            );
            said.push(line.clone());
        }
        said.sort();
        said.dedup();
        assert_eq!(
            said.len(),
            EditRefusal::ALL.len(),
            "two refusals say the same thing: {said:?}"
        );
        // And the one this change is for names the way out, which is the
        // control the Text panel draws rather than a remedy that does not exist.
        assert!(paste_refusal(EditRefusal::Text).lines[0].contains("Convert it to paint"));
    }

    /// The reading `begin_float` takes, which is the half that can be checked:
    /// a layer holding a record refuses a paste, and taking the record off lets
    /// it through again.
    #[test]
    fn a_text_layer_is_what_the_float_gate_reads_as_a_refusal() {
        use umber_core::EditTarget;
        let mut stack = umber_core::LayerStack::new();
        assert_eq!(stack.active_refusal(EditTarget::Layer), None);

        assert!(stack.set_text(
            0,
            umber_core::textobj::TextObject::new(
                umber_core::text::TextBlock {
                    text: "A caption".into(),
                    size: 48.0,
                    line_spacing: 1.2,
                    tracking: 0.0,
                    align: umber_core::text::Align::Left,
                },
                umber_core::textobj::TextFace {
                    family: "Archivo".into(),
                    style: "Regular".into(),
                    postscript: String::new(),
                },
                Color::new(0.1, 0.1, 0.1, 1.0),
                umber_core::textobj::Placement::identity(PixelRect {
                    x: 0,
                    y: 0,
                    width: 64,
                    height: 24,
                }),
            )
        ));
        assert_eq!(
            stack.active_refusal(EditTarget::Layer),
            Some(EditRefusal::Text)
        );
        assert!(stack.take_text(0).is_some());
        assert_eq!(stack.active_refusal(EditTarget::Layer), None);
    }

    /// A record for a test stack.
    fn a_record(caption: &str) -> umber_core::TextObject {
        umber_core::TextObject::new(
            umber_core::text::TextBlock {
                text: caption.to_string(),
                size: 48.0,
                line_spacing: 1.2,
                tracking: 0.0,
                align: umber_core::text::Align::Left,
            },
            umber_core::TextFace {
                family: "Archivo".into(),
                style: "Regular".into(),
                postscript: String::new(),
            },
            Color::new(0.1, 0.1, 0.1, 1.0),
            umber_core::Placement::identity(PixelRect {
                x: 0,
                y: 0,
                width: 64,
                height: 24,
            }),
        )
    }

    /// **An undo puts the record back on the layer the patch names, not the row
    /// it used to be in.**
    ///
    /// Stack order is a `Vec` order: a reorder moves every row and moves no
    /// slot. An entry that recorded a *position* would put the caption on
    /// whichever layer had since moved into that row, which is a layer nobody
    /// edited quietly gaining somebody else's text.
    ///
    /// This is `App::reverse`'s riskiest line, driven directly, because
    /// `UmberApp` is built around an `EventLoopProxy` and cannot exist in a test
    /// — and because the history module's own model of this arm hard-codes index
    /// 0 and can see none of it.
    ///
    /// **The target has to end up somewhere that is not index 0**, which the
    /// first draft of this got wrong: it reordered the stack so the layer
    /// holding the record landed at the bottom, which is exactly the position a
    /// hard-coded implementation would use. Replacing the lookup with a literal
    /// `0` left it green. Measured, not reasoned.
    #[test]
    fn an_undo_puts_the_record_back_on_the_layer_the_patch_names() {
        let mut stack = umber_core::LayerStack::new();
        let bottom = stack.active_slot().expect("a fresh stack has a layer");
        let top = stack.add().expect("room for a second");
        assert_ne!(bottom, top);
        assert!(stack.set_text(0, a_record("The lower one")));

        // Reordered, so the layer holding the record is no longer in the row it
        // was in — and, load-bearing, no longer in row 0.
        assert!(stack.move_up(0).is_some());
        assert_eq!(stack.layers()[0].slot(), Some(top));
        assert_eq!(stack.layers()[1].slot(), Some(bottom));
        assert!(stack.text_at(0).is_none());

        let held = swap_text_at_slot(&mut stack, bottom, Some(Box::new(a_record("As it was"))));
        assert_eq!(
            held.map(|t| t.block.text.clone()),
            Some("The lower one".to_string()),
            "the record came off the wrong layer"
        );
        assert_eq!(
            stack.text_at(1).map(|t| t.block.text.clone()),
            Some("As it was".to_string())
        );
        assert!(
            stack.text_at(0).is_none(),
            "a layer nobody edited was given somebody else's caption"
        );

        // `None` takes the record off, which is what undoing a *placement* does.
        assert!(swap_text_at_slot(&mut stack, bottom, None).is_some());
        assert!(stack.text_at(1).is_none());

        // A slot no layer holds answers nothing and changes nothing, which is a
        // patch whose layer has left the stack.
        assert!(stack.set_text(1, a_record("Still here")));
        assert!(swap_text_at_slot(&mut stack, 99, Some(Box::new(a_record("Nowhere")))).is_none());
        assert_eq!(
            stack.text_at(1).map(|t| t.block.text.clone()),
            Some("Still here".to_string())
        );
        assert!(stack.text_at(0).is_none());
    }

    /// **A text layer may only grow into pixels that are not there**, and this
    /// is the check that decides it.
    ///
    /// A placement records only where it landed on nothing, and `refusal_at`
    /// keeps that true inside the rectangle the text occupies. What neither
    /// covers is the part of the *new* rectangle that was never inside the old
    /// one: the artist may have painted there before the text was ever placed,
    /// and clearing it to make room would destroy paint with no way back,
    /// because alpha compositing is not invertible.
    #[test]
    fn text_grows_only_into_pixels_that_are_not_there() {
        let outer = PixelRect {
            x: 0,
            y: 0,
            width: 4,
            height: 3,
        };
        let inner = PixelRect {
            x: 1,
            y: 1,
            width: 2,
            height: 1,
        };
        let mut bytes = vec![0u8; (outer.area() * 4) as usize];
        assert!(rect_is_clear_outside(outer, Some(inner), &bytes));
        assert!(rect_is_clear_outside(outer, None, &bytes));

        // Paint *inside* the old rectangle is the text itself, which is exactly
        // what a re-render is allowed to clear.
        let at = |x: u32, y: u32| ((y * outer.width + x) * 4 + 3) as usize;
        bytes[at(1, 1)] = 255;
        bytes[at(2, 1)] = 200;
        assert!(
            rect_is_clear_outside(outer, Some(inner), &bytes),
            "the old text's own pixels were read as somebody's paint"
        );
        // With no old rectangle there is nothing that may be cleared at all.
        assert!(!rect_is_clear_outside(outer, None, &bytes));

        // One pixel of paint outside it, at the lowest alpha that is not
        // nothing, refuses the whole thing.
        bytes[at(3, 2)] = 1;
        assert!(
            !rect_is_clear_outside(outer, Some(inner), &bytes),
            "a re-render would have cleared paint it cannot put back"
        );

        // A short read is not permission. Refusing is the safe direction.
        assert!(!rect_is_clear_outside(outer, Some(inner), &[0u8; 4]));
    }

    /// The union is everywhere the old text was and everywhere the new one is
    /// going, and the write covers exactly it.
    ///
    /// Too tight on the first half leaves letters of the old caption standing;
    /// too tight on the second is a mark that is never written, which is
    /// `StrokeBuilder::bounds`' failure one feature along.
    #[test]
    fn the_rewritten_rectangle_covers_where_the_text_was_and_where_it_goes() {
        let rect = |x, y, width, height| PixelRect {
            x,
            y,
            width,
            height,
        };
        let a = rect(10, 20, 30, 10);
        let b = rect(5, 25, 10, 40);
        let u = union_rect(a, b);
        assert_eq!(u, rect(5, 20, 35, 45));
        // Order does not change it, and a rectangle unions with itself.
        assert_eq!(union_rect(b, a), u);
        assert_eq!(union_rect(a, a), a);
        // Contained is absorbed.
        assert_eq!(union_rect(a, rect(15, 22, 2, 2)), a);

        // And what is written into the union really is the new text where the
        // new text goes, with everything else left as the caller cleared it.
        let mut dest = vec![0u8; (u.area() * 4) as usize];
        let src = vec![7u8; (b.area() * 4) as usize];
        blit_into(&mut dest, u, &src, b);
        for y in u.y..u.y + u.height {
            for x in u.x..u.x + u.width {
                let at = (((y - u.y) * u.width + (x - u.x)) * 4) as usize;
                let inside = x >= b.x && x < b.x + b.width && y >= b.y && y < b.y + b.height;
                assert_eq!(
                    dest[at],
                    if inside { 7 } else { 0 },
                    "({x}, {y}) is {}",
                    if inside { "inside" } else { "outside" }
                );
            }
        }
    }

    #[test]
    fn a_modifier_overrides_the_strips_setting_for_one_gesture_and_no_longer() {
        // Every cell, against every setting. The two things this is here to
        // pin: nothing held is the setting *whatever* it is — a modifier
        // changes what one gesture does and never what the strip says — and
        // the pair together is Intersect rather than whichever of the two won
        // an `if`/`else if`, which is what the old two-armed version would have
        // done had Intersect been bolted onto it.
        for setting in SelectionOp::ALL {
            assert_eq!(combined_selection_op(false, false, setting), setting);
            assert_eq!(
                combined_selection_op(true, false, setting),
                SelectionOp::Add
            );
            assert_eq!(
                combined_selection_op(false, true, setting),
                SelectionOp::Subtract
            );
            assert_eq!(
                combined_selection_op(true, true, setting),
                SelectionOp::Intersect
            );
        }
    }

    #[test]
    fn a_modifier_is_held_from_its_key_going_down_to_its_coming_up() {
        use winit::keyboard::KeyCode;
        let none = ModifiersState::empty();
        let ctrl = modifiers_after(none, KeyCode::ControlLeft, true);
        assert_eq!(ctrl, ModifiersState::CONTROL);
        // Another key changes nothing, and nor does a second modifier's going.
        assert_eq!(modifiers_after(ctrl, KeyCode::KeyZ, true), ctrl);
        let both = modifiers_after(ctrl, KeyCode::ShiftRight, true);
        assert_eq!(both, ModifiersState::CONTROL | ModifiersState::SHIFT);
        assert_eq!(modifiers_after(both, KeyCode::ShiftRight, false), ctrl);
        assert_eq!(modifiers_after(ctrl, KeyCode::ControlLeft, false), none);
    }

    #[test]
    fn a_document_out_of_another_format_is_offered_an_ora_name() {
        for (title, offered) in [
            ("Untitled 2", "Untitled 2.ora"),
            ("photo.png", "photo.ora"),
            ("Page.CLIP", "Page.ora"),
            ("hands.ora", "hands.ora"),
            ("sketch.v2", "sketch.v2.ora"),
        ] {
            assert_eq!(suggested_name(title), offered);
        }
    }

    #[test]
    fn a_saved_file_always_ends_up_openable() {
        // `docimport` dispatches on the extension, so a document saved as plain
        // `sketch` would be refused by name the next time it was opened.
        assert_eq!(with_extension("sketch".into()), PathBuf::from("sketch.ora"));
        assert_eq!(
            with_extension("sketch.ora".into()),
            PathBuf::from("sketch.ora"),
            "an extension already there must not be doubled"
        );
        assert_eq!(
            with_extension("sketch.ORA".into()),
            PathBuf::from("sketch.ORA"),
            "the case of an extension is not Umber's to change"
        );
        assert_eq!(
            with_extension("sketch.v2".into()),
            PathBuf::from("sketch.v2.ora"),
            "the name the user typed must survive whole"
        );
    }
}
