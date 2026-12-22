//! [`DmxSender`] — a paced background transmit thread.
//!
//! The render/update thread `submit`s the newest [`DmxFrame`] into a shared
//! latest-wins cell; a background thread re-sends that frame at a fixed rate
//! (DMX keep-alive, so fixtures don't time out on static content). Submitting
//! never blocks on the socket and never queues stale frames.

use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crossbeam::channel::{RecvTimeoutError, Sender, bounded};

use crate::dmx::DmxFrame;
use crate::transport::DmxTransport;

pub struct DmxSender {
    latest: Arc<Mutex<DmxFrame>>,
    shutdown: Sender<()>,
    handle: Option<JoinHandle<()>>,
}

impl DmxSender {
    /// Spawn a sender that drives `transport` at `fps` frames per second
    /// (clamped to a sane floor). Default lighting rate is 44 Hz.
    pub fn spawn(mut transport: Box<dyn DmxTransport>, fps: f32) -> Self {
        let latest = Arc::new(Mutex::new(DmxFrame::new()));
        let (sd_tx, sd_rx) = bounded::<()>(1);
        let latest_thread = Arc::clone(&latest);
        let interval = Duration::from_secs_f32(1.0 / fps.clamp(1.0, 60.0));

        let handle = std::thread::spawn(move || {
            // Pace on an absolute schedule: advance the deadline by exactly one
            // `interval` each tick so send latency (lock + clone + packetise +
            // send_to) does not accumulate into drift. `crossbeam::channel::tick`
            // reschedules relative to delivery, which at 44 Hz dropped the real
            // rate to ~37 Hz; this holds the configured rate.
            let mut next = Instant::now() + interval;
            let send_latest = |transport: &mut Box<dyn DmxTransport>| {
                let frame = match latest_thread.lock() {
                    Ok(g) => g.clone(),
                    Err(p) => p.into_inner().clone(),
                };
                if !frame.is_empty() {
                    transport.send(&frame);
                }
            };
            loop {
                match sd_rx.recv_deadline(next) {
                    // Shutdown signalled, or the sender was dropped: the last
                    // frame submitted goes out once more, so a blackout
                    // submitted just before stopping reaches the fixtures
                    // rather than leaving them holding the look before it
                    // (kovvbojAV/kovvboj#39). One best-effort send, as every
                    // tick is: a send the network refuses isn't retried.
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => {
                        send_latest(&mut transport);
                        break;
                    }
                    // Deadline reached — time to transmit.
                    Err(RecvTimeoutError::Timeout) => {
                        next += interval;
                        // If we fell badly behind (e.g. the thread was
                        // descheduled), resync rather than bursting to catch up.
                        let now = Instant::now();
                        if next <= now {
                            next = now + interval;
                        }
                        send_latest(&mut transport);
                    }
                }
            }
        });

        Self {
            latest,
            shutdown: sd_tx,
            handle: Some(handle),
        }
    }

    /// Replace the frame the transmit thread re-sends each tick. Latest wins;
    /// this is non-blocking and cheap.
    pub fn submit(&self, frame: DmxFrame) {
        match self.latest.lock() {
            Ok(mut g) => *g = frame,
            Err(p) => *p.into_inner() = frame,
        }
    }

    /// Read the latest frame without removing it. Useful for UI mirrors.
    pub fn peek_latest(&self) -> DmxFrame {
        match self.latest.lock() {
            Ok(g) => g.clone(),
            Err(p) => p.into_inner().clone(),
        }
    }

    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        let _ = self.shutdown.send(());
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for DmxSender {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dmx::Universe;

    /// Records every universe-0 byte-0 value it is asked to send.
    struct MockTransport {
        sent: Arc<Mutex<Vec<u8>>>,
    }
    impl DmxTransport for MockTransport {
        /// Universe 1's first byte, or 255 for a frame without universe 1,
        /// so a frame that shouldn't have been sent at all still shows.
        fn send(&mut self, frame: &DmxFrame) {
            let byte = frame.get(1).map_or(255, |u: &Universe| u[0]);
            self.sent.lock().unwrap().push(byte);
        }
    }

    /// The bug (kovvbojAV/kovvboj#39, #63's review): a frame submitted just
    /// before stopping, a blackout say, was dropped with the sender, because
    /// the thread left on the shutdown signal without another send. Fixtures
    /// held the look before it. It's sent on the way out now.
    #[test]
    fn the_last_frame_submitted_is_sent_before_it_stops() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let transport = Box::new(MockTransport {
            sent: Arc::clone(&sent),
        });
        let frame = |byte| {
            let mut frame = DmxFrame::new();
            frame.set(1, [byte; 512]);
            frame
        };
        // 20 Hz: a look goes out on a tick, then the blackout is submitted
        // and the sender stopped at once, between ticks.
        let sender = DmxSender::spawn(transport, 20.0);
        sender.submit(frame(42));
        let start = Instant::now();
        while sent.lock().unwrap().is_empty() && start.elapsed() < Duration::from_secs(2) {
            std::thread::sleep(Duration::from_millis(1));
        }
        sender.submit(frame(0));
        sender.shutdown();
        let sent = sent.lock().unwrap();
        assert_eq!(sent.first(), Some(&42), "the look went out on a tick");
        assert_eq!(sent.last(), Some(&0), "and the blackout after it: {sent:?}");
    }

    #[test]
    fn paces_and_resends_latest() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let transport = Box::new(MockTransport {
            sent: Arc::clone(&sent),
        });
        // 60 Hz → ~16 ms ticks.
        let sender = DmxSender::spawn(transport, 60.0);

        let mut frame = DmxFrame::new();
        frame.universe_mut(1)[0] = 42;
        sender.submit(frame);

        // Wait for several ticks; the same value should be re-sent (keep-alive).
        // Poll instead of a fixed sleep: a loaded CI runner can miss 16 ms ticks.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while sent.lock().unwrap().len() < 3 && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        sender.shutdown();

        let values = sent.lock().unwrap();
        assert!(
            values.len() >= 2,
            "expected multiple keep-alive sends, got {}",
            values.len()
        );
        assert!(
            values.iter().all(|&v| v == 42),
            "all sends carry latest frame"
        );
    }

    #[test]
    fn peek_latest_returns_submitted_frame() {
        let transport = Box::new(MockTransport {
            sent: Arc::new(Mutex::new(Vec::new())),
        });
        let sender = DmxSender::spawn(transport, 60.0);

        let mut frame = DmxFrame::new();
        frame.universe_mut(1)[0] = 42;
        sender.submit(frame.clone());
        assert_eq!(sender.peek_latest().get(1).map(|u| u[0]), Some(42));

        let mut frame2 = DmxFrame::new();
        frame2.universe_mut(1)[0] = 99;
        sender.submit(frame2);
        assert_eq!(sender.peek_latest().get(1).map(|u| u[0]), Some(99));

        sender.shutdown();
    }

    #[test]
    fn empty_frame_is_not_sent() {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let transport = Box::new(MockTransport {
            sent: Arc::clone(&sent),
        });
        let sender = DmxSender::spawn(transport, 60.0);
        std::thread::sleep(Duration::from_millis(50));
        sender.shutdown();
        assert!(sent.lock().unwrap().is_empty());
    }
}
