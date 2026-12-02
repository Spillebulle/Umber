//! When the graphics chip finished a frame.
//!
//! `Queue::on_submitted_work_done` is the only answer every platform has: a
//! timestamp query needs a feature Umber does not ask for, and a tile based chip
//! may not offer it. The callback runs on whatever thread next polls the device,
//! so something has to poll, and the frame loop cannot be relied on: the slow
//! frames are the ones it is blocked in.
//!
//! So a thread of its own asks the device, and never waits inside it.
//! `PollType::Wait` would be neater and is wrong: wgpu holds the device's fence
//! lock for the length of the wait and `Queue::submit` needs the same lock, so
//! the frame loop would be held up by the thing timing it.
//!
//! It exists only while somebody is looking at the figures. Dropping it stops
//! the thread and waits for it.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Between two questions. Half a millisecond is the reading's own error.
const EVERY: Duration = Duration::from_micros(500);

/// One frame the chip has finished.
pub struct Finished {
    pub serial: u64,
    pub submitted: Instant,
    pub at: Instant,
}

pub struct GpuClock {
    tx: Sender<Finished>,
    rx: Receiver<Finished>,
    /// What was handed over and not yet answered for, oldest first, and what
    /// came home before its turn.
    order: Order,
    /// Frames submitted and not finished.
    waiting: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Nothing says the callbacks of one poll run in the order of their submissions,
/// and what a frame cost is read off when the one before it ended.
#[derive(Default)]
struct Order {
    out: VecDeque<u64>,
    early: Vec<Finished>,
}

impl Order {
    fn next(&mut self) -> Option<Finished> {
        let due = self.out.front()?;
        let at = self.early.iter().position(|f| f.serial == *due)?;
        self.out.pop_front();
        Some(self.early.swap_remove(at))
    }
}

impl GpuClock {
    /// `None` where the thread could not be started, which costs the figure and
    /// nothing else.
    pub fn start(device: &wgpu::Device) -> Option<Self> {
        let (tx, rx) = channel();
        let waiting = Arc::new(AtomicU32::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new()
            .name("umber-gpu-clock".to_owned())
            .spawn({
                let (device, waiting, stop) = (device.clone(), waiting.clone(), stop.clone());
                move || {
                    while !stop.load(Ordering::Relaxed) {
                        if waiting.load(Ordering::Relaxed) == 0 {
                            // Until `note` or the drop. A wake that came first
                            // is kept, so neither can be missed.
                            std::thread::park();
                            continue;
                        }
                        // An error is a device that has gone, which the frame
                        // loop meets for itself and reports.
                        if device.poll(wgpu::PollType::Poll).is_err() {
                            return;
                        }
                        std::thread::sleep(EVERY);
                    }
                }
            })
            .map_err(|e| log::warn!("nothing to time the graphics chip with: {e}"))
            .ok()?;
        Some(Self {
            tx,
            rx,
            order: Order::default(),
            waiting,
            stop,
            thread: Some(thread),
        })
    }

    /// Time everything handed to the queue so far, as frame `serial`. Called
    /// straight after its submission.
    pub fn note(&mut self, queue: &wgpu::Queue, serial: u64, submitted: Instant) {
        self.order.out.push_back(serial);
        self.waiting.fetch_add(1, Ordering::Relaxed);
        let (tx, waiting) = (self.tx.clone(), self.waiting.clone());
        queue.on_submitted_work_done(move || {
            waiting.fetch_sub(1, Ordering::Relaxed);
            // Nobody listening is a clock that has been put away.
            let _ = tx.send(Finished {
                serial,
                submitted,
                at: Instant::now(),
            });
        });
        if let Some(thread) = &self.thread {
            thread.thread().unpark();
        }
    }

    /// The oldest frame finished and not yet told. Never waits.
    pub fn finished(&mut self) -> Option<Finished> {
        // `try_iter` ends on an empty channel and on a closed one alike, and
        // this one cannot be closed: `tx` is the other half of `self`.
        self.order.early.extend(self.rx.try_iter());
        self.order.next()
    }
}

impl Drop for GpuClock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_noticed_early_waits_for_the_ones_before_it() {
        let now = Instant::now();
        let done = |serial| Finished {
            serial,
            submitted: now,
            at: now,
        };
        let mut order = Order::default();
        order.out.extend([7, 8, 9]);
        order.early.push(done(9));
        order.early.push(done(8));
        assert!(order.next().is_none());
        order.early.push(done(7));
        let told: Vec<u64> = std::iter::from_fn(|| order.next().map(|f| f.serial)).collect();
        assert_eq!(told, [7, 8, 9]);
    }

    #[test]
    fn a_submission_is_timed_with_nobody_else_polling() {
        let _guard = crate::gputest::lock();
        let Some(gpu) = crate::gputest::gpu() else {
            return;
        };
        let mut clock = GpuClock::start(&gpu.device).expect("a thread");
        let submitted = Instant::now();
        for serial in [3, 4] {
            gpu.queue.submit(None);
            clock.note(&gpu.queue, serial, submitted);
        }
        let mut seen = Vec::new();
        let until = Instant::now() + Duration::from_secs(20);
        while seen.len() < 2 && Instant::now() < until {
            while let Some(done) = clock.finished() {
                assert!(done.at >= done.submitted);
                seen.push(done.serial);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(seen, [3, 4], "in the order they were handed over");
    }
}
