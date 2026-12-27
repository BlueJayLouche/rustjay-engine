//! Audio device enumeration, the input stream, and the analysis thread.
//!
//! The cpal callback only downmixes and queues samples. Everything else — the
//! beat tracker, the 8 bands, the spectrum — runs on the analysis thread, so
//! nothing heavy happens on the OS audio thread.

use crate::analysis::{Activation, Analysis, Command, Snapshot};
use crate::fft::{AudioConfig, AudioOutput, process_audio_frame};

use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{FromSample, SizedSample};
use crossbeam::queue::ArrayQueue;
use realfft::RealFftPlanner;
use rustfft::num_complex::Complex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

pub fn list_audio_devices() -> Vec<String> {
    let host = cpal::default_host();
    match host.input_devices() {
        Ok(devices) => devices
            .filter_map(|d| d.description().ok().map(|desc| desc.name().to_string()))
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// The analysis's latest snapshot, when the audio of its last frame was
/// captured (so a reader can project the beat phase to now), and when it was
/// published (so a reader can tell a dead thread's from a busy one's).
#[derive(Clone, Copy)]
pub(crate) struct Published {
    pub snapshot: Snapshot,
    pub at: Instant,
    pub stamped: Instant,
}

/// cpal's error kinds, by code: the error callback stores one's index + 1
/// (0 is none), with no lock or allocation on the OS audio thread.
pub(crate) const STREAM_ERRORS: [cpal::ErrorKind; 14] = {
    use cpal::ErrorKind as K;
    [
        K::DeviceBusy,
        K::DeviceChanged,
        K::DeviceNotAvailable,
        K::HostUnavailable,
        K::InvalidInput,
        K::PermissionDenied,
        K::RealtimeDenied,
        K::ResourceExhausted,
        K::StreamInvalidated,
        K::UnsupportedConfig,
        K::UnsupportedOperation,
        K::Xrun,
        K::BackendError,
        K::Other,
    ]
};

/// Whether an error leaves the stream running, by cpal's docs: an overrun
/// ("a potential audio glitch"), a reroute ("no rebuild is required"), a
/// refused real-time priority ("audio will still play"). Any other kind,
/// or a future one, ends it (#379).
pub(crate) fn leaves_stream_running(kind: cpal::ErrorKind) -> bool {
    use cpal::ErrorKind as K;
    matches!(kind, K::Xrun | K::DeviceChanged | K::RealtimeDenied)
}

/// The error callback's report: `kind`'s code, unless it leaves the stream
/// running and an error is already waiting, which may be one that ended it
/// and must not be lost to a later overrun. Lock-free, for the OS audio
/// thread.
pub(crate) fn report_error(stream_error: &AtomicU8, kind: cpal::ErrorKind) {
    let code = error_code(kind);
    if leaves_stream_running(kind) {
        let _ = stream_error.compare_exchange(0, code, Ordering::Relaxed, Ordering::Relaxed);
    } else {
        stream_error.store(code, Ordering::Relaxed);
    }
}

pub(crate) fn error_code(kind: cpal::ErrorKind) -> u8 {
    STREAM_ERRORS
        .iter()
        .position(|k| *k == kind)
        .map_or(u8::MAX, |i| i as u8 + 1)
}

/// The input stream: downmix to mono and queue. A full queue drops the
/// sample and counts it rather than block or allocate on the audio thread.
pub(crate) fn build_stream<T>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    queue: Arc<ArrayQueue<f32>>,
    dropped: Arc<AtomicU32>,
    running: Arc<AtomicBool>,
    stream_error: Arc<AtomicU8>,
) -> anyhow::Result<cpal::Stream>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels.max(1) as usize;
    let stream = device.build_input_stream(
        config,
        move |data: &[T], _: &cpal::InputCallbackInfo| {
            capture(data, channels, &running, &queue, &dropped)
        },
        // Only the kind's code: cpal can call this on the OS audio thread
        // (CoreAudio's IO thread), where logging can lock and allocate.
        // `AudioAnalyzer::take_stream_ended` logs it.
        move |err| report_error(&stream_error, err.kind()),
        None,
    )?;
    Ok(stream)
}

/// The input callback's work, on the OS audio thread: each frame of
/// `channels` samples, mixed down to mono, onto the queue. A full queue drops
/// the sample and counts it rather than block or allocate (#338); nothing
/// while not running. Named so it can be tested without a device (#376).
pub(crate) fn capture<T>(
    data: &[T],
    channels: usize,
    running: &AtomicBool,
    queue: &ArrayQueue<f32>,
    dropped: &AtomicU32,
) where
    T: SizedSample,
    f32: FromSample<T>,
{
    if !running.load(Ordering::Acquire) {
        return;
    }
    for frame in data.chunks(channels) {
        let mono = frame.iter().map(|&s| s.to_sample::<f32>()).sum::<f32>() / channels as f32;
        if queue.push(mono).is_err() {
            dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// A sample the analysis can take: a driver glitch or a broken virtual device
/// can send NaN, inf or huge values, which latched the bands' smoothing and
/// the levels' running peak (#341).
///
/// ponytail: ±16 is 24 dB over full scale, more than any real input reaches;
/// louder is clipped there, not rejected.
fn sane(s: f32) -> f32 {
    if s.is_finite() {
        s.clamp(-16.0, 16.0)
    } else {
        0.0
    }
}

/// Everything the analysis thread owns, moved onto it.
pub(crate) struct AnalysisThread {
    pub sample_rate: f32,
    pub fft_size: usize,
    pub queue: Arc<ArrayQueue<f32>>,
    pub running: Arc<AtomicBool>,
    pub output: Arc<AudioOutput>,
    pub config: Arc<AudioConfig>,
    pub published: Arc<Mutex<Option<Published>>>,
    pub commands: Receiver<Command>,
}

impl AnalysisThread {
    pub(crate) fn spawn(self) -> std::io::Result<JoinHandle<()>> {
        std::thread::Builder::new()
            .name("rustjay-audio".into())
            .spawn(move || self.run())
    }

    fn run(self) {
        let mut analysis = Analysis::new(self.sample_rate);

        // The 8 bands and the spectrum, as before: back-to-back frames of
        // `fft_size`, unchanged so what's on screen doesn't change.
        let n = self.fft_size;
        let r2c = RealFftPlanner::<f32>::new().plan_fft_forward(n);
        let mut scratch = r2c.make_scratch_vec();
        let mut windowed = vec![0.0; n];
        let mut spectrum = vec![Complex::new(0.0, 0.0); n / 2 + 1];
        let mut magnitudes = vec![0.0; n / 2 + 1];
        let mut frame: Vec<f32> = Vec::with_capacity(n);
        let mut norm_peak = 0.01f32;
        let hann: Vec<f32> = (0..n)
            .map(|i| 0.5 * (1.0 - (std::f32::consts::TAU * i as f32 / n as f32).cos()))
            .collect();

        let mut block: Vec<f32> = Vec::with_capacity(4096);
        while self.running.load(Ordering::Acquire) {
            for cmd in self.commands.try_iter() {
                analysis.command(cmd);
            }
            let want = if self.config.model.load(Ordering::Relaxed) {
                Activation::Model
            } else {
                Activation::Flux
            };
            if analysis.activation() != want {
                analysis.set_activation(want);
            }
            let onsets = self.config.onset_model.load(Ordering::Relaxed);
            if analysis.onset_model() != onsets {
                analysis.set_onset_model(onsets);
            }
            block.clear();
            while block.len() < block.capacity() {
                match self.queue.pop() {
                    Some(s) => block.push(sane(s)),
                    None => break,
                }
            }
            if block.is_empty() {
                // ponytail: polls every 2 ms while the queue is empty (≤ 500
                // idle wake-ups/s, ≤ 2 ms added latency); waking it from the
                // callback would put a syscall on the audio thread.
                std::thread::sleep(Duration::from_millis(2));
                continue;
            }
            let frames = analysis.push(&block);
            for &s in &block {
                frame.push(s);
                if frame.len() == n {
                    process_audio_frame(
                        &frame,
                        self.sample_rate,
                        &hann,
                        &r2c,
                        &mut scratch,
                        &mut windowed,
                        &mut spectrum,
                        &mut magnitudes,
                        &mut norm_peak,
                        &self.output,
                        &self.config,
                    );
                    frame.clear();
                }
            }
            if frames > 0 {
                // ponytail: the queue's backlog is the delay; the part of a hop
                // after the last frame (< 10 ms) is ignored.
                let behind = Duration::from_secs_f32(self.queue.len() as f32 / self.sample_rate);
                let now = Instant::now();
                let published = Published {
                    snapshot: *analysis.snapshot(),
                    at: now.checked_sub(behind).unwrap_or(now),
                    stamped: now,
                };
                if let Ok(mut p) = self.published.lock() {
                    *p = Some(published);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::Source;

    /// The input callback without a device: it mixes each frame down to
    /// mono in any sample format, queues nothing while stopped, and counts
    /// what a full queue drops rather than block (#376, #338).
    #[test]
    fn the_input_callback_mixes_down_and_counts_what_a_full_queue_drops() {
        let (running, dropped) = (AtomicBool::new(true), AtomicU32::new(0));
        let queue = ArrayQueue::new(8);
        let drain = |q: &ArrayQueue<f32>| std::iter::from_fn(|| q.pop()).collect::<Vec<_>>();
        // Stereo f32: each frame's mean.
        capture(&[0.5f32, -0.5, 1.0, 0.0], 2, &running, &queue, &dropped);
        assert_eq!(drain(&queue), [0.0, 0.5]);
        // i16 and unsigned u8, whose silence is 128.
        capture(&[i16::MIN, i16::MIN], 2, &running, &queue, &dropped);
        capture(&[128u8, 128, 255, 255], 2, &running, &queue, &dropped);
        let got = drain(&queue);
        assert!(
            (got[0] + 1.0).abs() < 1e-6 && got[1].abs() < 1e-6 && (got[2] - 1.0).abs() < 0.01,
            "{got:?}"
        );
        // Stopped: nothing.
        running.store(false, Ordering::Release);
        capture(&[0.25f32; 4], 1, &running, &queue, &dropped);
        assert!(queue.is_empty());
        // Mono, through a full queue: it keeps the first 8 as they came and
        // counts the 3 that didn't fit (a stereo-only downmix, or a queue
        // that kept the newest, would read otherwise).
        running.store(true, Ordering::Release);
        let ramp: Vec<f32> = (0..11).map(|i| i as f32).collect();
        capture(&ramp, 1, &running, &queue, &dropped);
        assert_eq!(dropped.load(Ordering::Relaxed), 3);
        assert_eq!(drain(&queue), [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]);
    }

    /// One NaN, inf or ~1e20 sample from a broken driver: the bands, the
    /// volume and the levels stay finite, and the Mix level comes back (#341).
    #[test]
    fn hostile_samples_dont_latch_the_analysis() {
        let rate = 48_000;
        let queue = Arc::new(ArrayQueue::new(rate * 4));
        let output = Arc::new(AudioOutput::new(1024));
        let published = Arc::new(Mutex::new(None));
        let running = Arc::new(AtomicBool::new(true));
        let (_commands, rx) = std::sync::mpsc::channel();
        let mut seed = 1u32;
        for i in 0..rate * 4 {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let noise = 0.1 * ((seed >> 8) as f32 / (1 << 23) as f32 - 1.0);
            let _ = queue.push(match i {
                48_000 => f32::NAN,
                72_000 => f32::INFINITY,
                96_000 => 1e20,
                _ => noise,
            });
        }
        let thread = AnalysisThread {
            sample_rate: rate as f32,
            fft_size: 1024,
            queue: Arc::clone(&queue),
            running: Arc::clone(&running),
            output: Arc::clone(&output),
            config: Arc::new(AudioConfig::new()),
            published: Arc::clone(&published),
            commands: rx,
        }
        .spawn()
        .unwrap();
        while !queue.is_empty() {
            assert!(!thread.is_finished(), "the analysis thread died");
            std::thread::sleep(Duration::from_millis(5));
        }
        running.store(false, Ordering::Release);
        thread.join().unwrap();
        let volume = f32::from_bits(output.volume.load(Ordering::Relaxed));
        assert!(volume.is_finite(), "volume {volume}");
        let p = published.lock().unwrap().expect("published");
        let levels = p.snapshot.sources.map(|s| s.level);
        assert!(levels.iter().all(|l| l.is_finite()), "{levels:?}");
        assert!(levels[Source::Mix as usize] > 0.1, "Mix level {levels:?}");
    }

    /// A frame's audio was captured as long before it was published as the
    /// queue still held then: the backlog puts `at` behind `stamped` (#338).
    #[test]
    fn a_backlog_puts_at_behind_stamped() {
        let rate = 48_000;
        let queue = Arc::new(ArrayQueue::new(rate * 2));
        for _ in 0..rate * 2 {
            let _ = queue.push(0.0);
        }
        let published = Arc::new(Mutex::new(None));
        let running = Arc::new(AtomicBool::new(true));
        let (_commands, rx) = std::sync::mpsc::channel();
        // Held, so the thread publishes its first block and then stops.
        let hold = published.lock().unwrap();
        let thread = AnalysisThread {
            sample_rate: rate as f32,
            fft_size: 1024,
            queue: Arc::clone(&queue),
            running: Arc::clone(&running),
            output: Arc::new(AudioOutput::new(1024)),
            config: Arc::new(AudioConfig::new()),
            published: Arc::clone(&published),
            commands: rx,
        }
        .spawn()
        .unwrap();
        while queue.len() == rate * 2 {
            assert!(!thread.is_finished(), "the analysis thread died");
            std::thread::sleep(Duration::from_millis(1));
        }
        running.store(false, Ordering::Release);
        drop(hold);
        thread.join().unwrap();
        let p = published.lock().unwrap().expect("published");
        let behind = (p.stamped - p.at).as_secs_f32();
        // 2 s queued, less the first block (4096 samples, 85 ms).
        assert!((1.8..=2.0).contains(&behind), "at is {behind} s behind");
    }

    /// `AudioAnalyzer::set_model`, flipped while the analysis thread runs,
    /// moves the tracker, both ways: after 8 s of kicks its grid is an
    /// offline `Analysis`'s switched at the same point, not one left on the
    /// old activation.
    #[test]
    fn the_beat_model_switch_reaches_the_running_analysis_thread() {
        use crate::analysis::{Activation, Analysis};
        let rate = 48_000;
        let lead = rate / 100;
        // A kick every half second: a decaying 55 Hz sine.
        let kicks: Vec<f32> = (0..rate * 8)
            .map(|i| {
                let t = (i % (rate / 2)) as f32 / rate as f32;
                0.5 * (std::f32::consts::TAU * 55.0 * t).sin() * (-t / 0.1).exp()
            })
            .collect();
        let act = |model| {
            if model {
                Activation::Model
            } else {
                Activation::Flux
            }
        };
        // A frame of silence on `from`, one on `early`, then the kicks on `to`.
        let offline = |from, early, to| {
            let mut a = Analysis::new(rate as f32);
            a.set_activation(act(from));
            a.push(&vec![0.0; lead]);
            a.set_activation(act(early));
            a.push(&vec![0.0; lead]);
            a.set_activation(act(to));
            a.push(&kicks);
            a.snapshot().grid
        };
        for (from, to) in [(false, true), (true, false)] {
            let analyzer = crate::AudioAnalyzer::new();
            analyzer.set_model(from);
            let queue = Arc::new(ArrayQueue::new(rate * 4));
            let published = Arc::new(Mutex::new(None::<Published>));
            let running = Arc::new(AtomicBool::new(true));
            let (_commands, rx) = std::sync::mpsc::channel();
            let thread = AnalysisThread {
                sample_rate: rate as f32,
                fft_size: 1024,
                queue: Arc::clone(&queue),
                running: Arc::clone(&running),
                output: Arc::new(AudioOutput::new(1024)),
                config: Arc::clone(&analyzer.config),
                published: Arc::clone(&published),
                commands: rx,
            }
            .spawn()
            .unwrap();
            let frame = || published.lock().unwrap().map(|p| p.snapshot.frame);
            let alive = || assert!(!thread.is_finished(), "the analysis thread died");
            let wait_past = |f: Option<u64>| {
                while frame() <= f {
                    alive();
                    std::thread::sleep(Duration::from_millis(1));
                }
            };
            for _ in 0..lead {
                let _ = queue.push(0.0);
            }
            wait_past(None);
            let first = frame();
            analyzer.set_model(to);
            // The thread reads the switch at the top of each pass: the pass
            // after this frame's publish started after the switch.
            for _ in 0..lead {
                let _ = queue.push(0.0);
            }
            wait_past(first);
            for &s in &kicks {
                while queue.push(s).is_err() {
                    alive();
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            while !queue.is_empty() {
                alive();
                std::thread::sleep(Duration::from_millis(5));
            }
            running.store(false, Ordering::Release);
            thread.join().unwrap();
            let grid = published.lock().unwrap().expect("published").snapshot.grid;
            let stayed = offline(from, from, from);
            let switched = [offline(from, from, to), offline(from, to, to)];
            assert!(
                !switched.contains(&stayed),
                "the kicks don't tell the trackers apart"
            );
            assert!(
                switched.contains(&grid),
                "switched {from} -> {to}: {grid:?}, left on {from}: {stayed:?}"
            );
        }
    }

    /// `AudioAnalyzer::set_onset_model`, flipped while the analysis thread
    /// runs, switches it, both ways. On 3 s of fresh white noise the DSP's kick band
    /// fires while its means settle (22 times), and the model's kick head,
    /// which then makes the Kick onsets, hardly does (once).
    #[test]
    fn the_onset_model_switch_reaches_the_running_analysis_thread() {
        let kicks = |from: bool, to: bool| {
            let rate = 48_000;
            let analyzer = crate::AudioAnalyzer::new();
            analyzer.set_onset_model(from);
            let queue = Arc::new(ArrayQueue::new(rate * 4));
            let published = Arc::new(Mutex::new(None));
            let running = Arc::new(AtomicBool::new(true));
            let (_commands, rx) = std::sync::mpsc::channel();
            let thread = AnalysisThread {
                sample_rate: rate as f32,
                fft_size: 1024,
                queue: Arc::clone(&queue),
                running: Arc::clone(&running),
                output: Arc::new(AudioOutput::new(1024)),
                config: Arc::clone(&analyzer.config),
                published: Arc::clone(&published),
                commands: rx,
            }
            .spawn()
            .unwrap();
            // A frame of silence, so the thread has run on `from` first.
            for _ in 0..rate / 100 {
                let _ = queue.push(0.0);
            }
            while published.lock().unwrap().is_none() {
                assert!(!thread.is_finished(), "the analysis thread died");
                std::thread::sleep(Duration::from_millis(1));
            }
            analyzer.set_onset_model(to);
            let mut seed = 1u32;
            for _ in 0..rate * 3 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let _ = queue.push(0.1 * ((seed >> 8) as f32 / (1 << 23) as f32 - 1.0));
            }
            while !queue.is_empty() {
                assert!(!thread.is_finished(), "the analysis thread died");
                std::thread::sleep(Duration::from_millis(5));
            }
            running.store(false, Ordering::Release);
            thread.join().unwrap();
            let p = published.lock().unwrap().expect("published");
            p.snapshot.sources[Source::Kick as usize].onsets
        };
        let (flux, model) = (kicks(true, false), kicks(false, true));
        assert!(
            model * 4 < flux,
            "kick onsets on noise: switched to flux {flux}, to the model {model}"
        );
    }
}
