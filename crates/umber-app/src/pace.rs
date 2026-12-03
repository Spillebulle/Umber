//! When a frame is drawn on Android: once for each tick of the display, with the
//! pen read as late as it can be.
//!
//! Left to itself the loop reads the pen, builds the frame and then waits inside
//! `get_current_texture` for a buffer. What the pen did during that wait is not
//! in the frame, and the buffers fill up: a frame drawn faster than the display
//! takes them is shown behind the ones already queued. On a tablet that is the
//! mark trailing the nib.
//!
//! So a frame waits here instead, where the loop still reads events, and starts
//! on the display's own tick with everything that arrived before it. The surface
//! is asked for `Mailbox` where there is one, so a frame that is late replaces the
//! one queued before it and does not stand behind it for the rest of the stroke.
//!
//! [`Pace`] is the rule and has no Android in it. [`Pacer`] is the thread.

use std::time::{Duration, Instant};

/// Frames the chip may have at once. One would stop it working while the next is
/// recorded, which on a large page is a third of the frame rate. Three is another
/// whole frame of delay.
const AT_ONCE: u32 = 2;

/// A display that has gone quiet may not stop Umber drawing.
const OVERDUE: Duration = Duration::from_millis(500);

/// Whether the next frame may be drawn.
#[derive(Debug)]
struct Pace {
    /// The display has ticked since the last frame began.
    ticked: bool,
    /// Somebody should be listening for the next tick.
    listen: bool,
    /// When a frame was first asked for and not drawn.
    waiting: Option<Instant>,
}

impl Pace {
    /// The first frame, and the first after a rest, wait for nothing.
    const fn new() -> Self {
        Self {
            ticked: true,
            listen: false,
            waiting: None,
        }
    }

    /// A frame is wanted and the chip has `busy` of them. `Some` is the moment it
    /// was first wanted, and draws it. After `None`, [`Pace::tick`] asks again.
    fn frame(&mut self, now: Instant, busy: u32) -> Option<Instant> {
        // Listening starts as a frame begins and not as it ends. A frame a little
        // longer than a tick would otherwise miss one and wait for the next, and
        // draw at half the rate.
        self.listen = true;
        let since = *self.waiting.get_or_insert(now);
        let overdue = now.saturating_duration_since(since) >= OVERDUE;
        let draw = overdue || (self.ticked && busy < AT_ONCE);
        self.ticked = false;
        if draw {
            self.waiting = None;
            return Some(since);
        }
        None
    }

    /// The display ticked. Answers whether a frame is waiting for it.
    fn tick(&mut self) -> bool {
        self.ticked = true;
        self.listen = false;
        self.waiting.is_some()
    }
}

#[cfg(target_os = "android")]
pub use listener::Pacer;

#[cfg(target_os = "android")]
mod listener {
    use std::ffi::{c_long, c_void};
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
    use std::time::Instant;

    use winit::window::Window;

    use super::Pace;

    /// `None` in the pace is a thread that could not listen, and every frame is
    /// then drawn when it is asked for.
    pub struct Pacer {
        shared: Arc<Shared>,
        /// Frames submitted and not finished.
        busy: Arc<AtomicU32>,
    }

    struct Shared {
        pace: Mutex<Option<Pace>>,
        listen: Condvar,
    }

    impl Shared {
        fn lock(&self) -> MutexGuard<'_, Option<Pace>> {
            self.pace.lock().unwrap_or_else(PoisonError::into_inner)
        }
    }

    impl Pacer {
        pub fn start(window: Arc<Window>) -> Self {
            let shared = Arc::new(Shared {
                pace: Mutex::new(Some(Pace::new())),
                listen: Condvar::new(),
            });
            let started = std::thread::Builder::new()
                .name("umber-display-tick".to_owned())
                .spawn({
                    let shared = shared.clone();
                    move || listen(&shared, &window)
                });
            if let Err(e) = started {
                log::warn!("nothing to listen for the display with: {e}");
                *shared.lock() = None;
            }
            Self {
                shared,
                busy: Arc::new(AtomicU32::new(0)),
            }
        }

        /// Whether to draw the frame that was asked for, and since when it has
        /// been wanted. One refused is asked for again on the next tick.
        pub fn frame(&self, device: &wgpu::Device) -> Option<Instant> {
            let now = Instant::now();
            // What tells `busy` that a frame is finished runs in here.
            let _ = device.poll(wgpu::PollType::Poll);
            let mut pace = self.shared.lock();
            let Some(pace) = pace.as_mut() else {
                return Some(now);
            };
            let answer = pace.frame(now, self.busy.load(Ordering::Acquire));
            self.shared.listen.notify_one();
            answer
        }

        /// Straight after a frame's submission.
        pub fn submitted(&self, queue: &wgpu::Queue) {
            self.busy.fetch_add(1, Ordering::AcqRel);
            let busy = self.busy.clone();
            queue.on_submitted_work_done(move || {
                busy.fetch_sub(1, Ordering::AcqRel);
            });
        }
    }

    unsafe extern "C" fn ticked(_at: c_long, data: *mut c_void) {
        // SAFETY: `data` is the flag `listen` is waiting on, which it keeps until
        // this has run.
        unsafe { &*data.cast::<AtomicBool>() }.store(true, Ordering::Release);
    }

    /// The thread. It has a looper of its own because the main thread's is read by
    /// `android-activity`, which logs an error for every callback it meets.
    fn listen(shared: &Shared, window: &Window) {
        // SAFETY: both make or answer with something belonging to this thread.
        let display = unsafe {
            ndk_sys::ALooper_prepare(0);
            ndk_sys::AChoreographer_getInstance()
        };
        if display.is_null() {
            log::warn!("Android has no display tick to draw by");
            *shared.lock() = None;
            window.request_redraw();
            return;
        }
        let flag = AtomicBool::new(false);
        loop {
            {
                let mut pace = shared.lock();
                while !pace.as_ref().is_some_and(|p| p.listen) {
                    pace = shared
                        .listen
                        .wait(pace)
                        .unwrap_or_else(PoisonError::into_inner);
                }
            }
            flag.store(false, Ordering::Release);
            // SAFETY: the callback runs inside `ALooper_pollOnce` on this thread,
            // and `flag` is not let go of before it has.
            unsafe {
                ndk_sys::AChoreographer_postFrameCallback(
                    display,
                    Some(ticked),
                    (&raw const flag).cast_mut().cast(),
                );
                while !flag.load(Ordering::Acquire) {
                    ndk_sys::ALooper_pollOnce(
                        -1,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    );
                }
            }
            if shared.lock().as_mut().is_some_and(Pace::tick) {
                window.request_redraw();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(start: Instant, n: u64) -> Instant {
        start + Duration::from_millis(n)
    }

    #[test]
    fn a_frame_after_a_rest_waits_for_nothing_and_the_next_waits_for_a_tick() {
        let start = Instant::now();
        let mut pace = Pace::new();
        assert_eq!(pace.frame(start, 0), Some(start));
        assert!(pace.listen, "nobody would hear the tick for the next frame");

        let asked = ms(start, 3);
        assert_eq!(pace.frame(asked, 0), None);
        // Every event of a drag asks, and the frame has been wanted since the
        // first.
        assert_eq!(pace.frame(ms(start, 7), 0), None);
        assert!(pace.tick(), "a frame is waiting");
        assert_eq!(pace.frame(ms(start, 11), 0), Some(asked));

        // Nobody wants another, so the tick wakes nothing.
        assert!(!pace.tick());
        assert!(!pace.listen, "the display would be listened to for ever");
        assert_eq!(pace.frame(ms(start, 900), 0), Some(ms(start, 900)));
    }

    #[test]
    fn a_frame_longer_than_a_tick_is_followed_at_once() {
        let start = Instant::now();
        let mut pace = Pace::new();
        assert!(pace.frame(start, 0).is_some());
        assert!(!pace.tick(), "the frame is still being drawn");
        assert!(pace.frame(ms(start, 13), 1).is_some());
    }

    #[test]
    fn a_chip_that_is_behind_is_given_no_more() {
        let start = Instant::now();
        let mut pace = Pace::new();
        assert!(pace.frame(start, AT_ONCE - 1).is_some());
        pace.tick();
        assert_eq!(pace.frame(ms(start, 11), AT_ONCE), None);
        assert!(pace.listen, "nothing would ask again");
        assert!(pace.tick());
        assert!(pace.frame(ms(start, 22), AT_ONCE - 1).is_some());
    }

    #[test]
    fn a_display_that_stops_ticking_does_not_stop_the_drawing() {
        let start = Instant::now();
        let mut pace = Pace::new();
        assert!(pace.frame(start, 0).is_some());
        let asked = ms(start, 1);
        assert_eq!(pace.frame(asked, 0), None);
        assert_eq!(pace.frame(asked + OVERDUE, AT_ONCE), Some(asked));
    }
}
