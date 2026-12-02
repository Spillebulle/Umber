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

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Between two questions. Half a millisecond is the reading's own error.
const EVERY: Duration = Duration::from_micros(500);
/// And while nothing is outstanding.
const IDLE: Duration = Duration::from_millis(4);

/// One frame the chip has finished.
pub struct Finished {
    pub serial: u64,
    pub submitted: Instant,
    pub at: Instant,
}

pub struct GpuClock {
    tx: Sender<Finished>,
    rx: Receiver<Finished>,
    /// Frames submitted and not finished.
    waiting: Arc<AtomicU32>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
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
                            std::thread::sleep(IDLE);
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
            waiting,
            stop,
            thread: Some(thread),
        })
    }

    /// Time everything handed to the queue so far, as frame `serial`. Called
    /// straight after its submission.
    pub fn note(&self, queue: &wgpu::Queue, serial: u64, submitted: Instant) {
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
    }

    /// The frames finished since this was last asked, oldest first. Never waits.
    pub fn finished(&self) -> impl Iterator<Item = Finished> + '_ {
        // `try_iter` ends on an empty channel and on a closed one alike, and
        // this one cannot be closed: `tx` is the other half of `self`.
        self.rx.try_iter()
    }
}

impl Drop for GpuClock {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_submission_is_timed_with_nobody_else_polling() {
        let _guard = crate::gputest::lock();
        let Some(gpu) = crate::gputest::gpu() else {
            return;
        };
        let clock = GpuClock::start(&gpu.device).expect("a thread");
        let submitted = Instant::now();
        for serial in [3, 4] {
            gpu.queue.submit(None);
            clock.note(&gpu.queue, serial, submitted);
        }
        let mut seen = Vec::new();
        let until = Instant::now() + Duration::from_secs(20);
        while seen.len() < 2 && Instant::now() < until {
            for done in clock.finished() {
                assert!(done.at >= done.submitted);
                seen.push(done.serial);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(seen, [3, 4], "in the order they were handed over");
    }
}
