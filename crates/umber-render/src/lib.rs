//! GPU rendering for Umber.
//!
//! # Frame structure
//!
//! 1. **Dab pass** — new dabs since the last frame are stamped into a scratch
//!    coverage texture with `max` blending, or — for a brush that asks to build
//!    up, which a sparse texture stamp must — with each dab compositing over
//!    the last.
//! 2. **Composite pass** — the whole layer stack and the scratch are combined,
//!    where either has changed, into a kept picture of the document, and the
//!    window is drawn from that under the camera transform. A document too
//!    large to keep one is drawn from its layers.
//! 3. **Commit** (at pointer-up only) — the scratch is baked into the active
//!    layer over the stroke's damaged rectangle, then cleared.
//!
//! Steps 1 and 2 are the per-frame cost. Layers live in a texture array that
//! the composite shader walks in one pass, so an extra layer costs a loop
//! iteration rather than a whole render pass, and only over what was painted.

pub mod canvas;
pub mod gpu;
mod picture;

pub use canvas::{
    BakedStack, CanvasRenderer, CaptureSlice, CompositeParams, DabStyle, DocumentCapture,
    EffectFrame, FloatParams, FloatSource, LayerDraw, LayerEffects, PageRefusal, ProbeParams,
    Screen, ScreenDraw, StrokeStyle, Thumbnail, Vram, effect_marks_nothing, text_reset_is_live,
};
pub use gpu::{Choice, Gpu};
