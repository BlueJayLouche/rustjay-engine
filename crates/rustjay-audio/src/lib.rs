//! rustjay-audio — real-time audio analysis: FFT bands, a beat tracker
//! (tempo, beat phase, downbeat), per-source levels and onsets.
//!
//! The main type is [`AudioAnalyzer`]: its audio callback only queues samples,
//! and an analysis thread runs [`analysis::Analysis`] and the FFT bands.

pub mod analysis;
pub(crate) mod device;
pub(crate) mod fft;
pub mod model;
pub mod routing;
mod tracker;

pub use device::list_audio_devices;
pub use fft::{DEFAULT_FFT_SIZE, FFT_SIZE_LABELS, FFT_SIZES};

use crate::analysis::{Command, FPS};
use crate::device::{AnalysisThread, Published, STREAM_ERRORS, build_stream};
use crate::fft::{AudioConfig, AudioOutput};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use crossbeam::queue::ArrayQueue;
use rustjay_core::AudioState;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// A tap older than this, in seconds, says nothing about the beat now.
const TAP_STALE: f64 = 2.0;

/// Seconds since the epoch, the clock `AudioState`'s taps are stamped with.
fn epoch_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// Real-time audio analyser: FFT bands, a beat tracker, per-source signals.
pub struct AudioAnalyzer {
    stream: Option<cpal::Stream>,
    running: Arc<AtomicBool>,
    /// The input stream's last error, as a `device::STREAM_ERRORS` code (0: none).
    stream_error: Arc<AtomicU8>,
    output: Arc<AudioOutput>,
    config: Arc<AudioConfig>,
    fft_size: usize,
    sample_rate: f32,
    thread: Option<JoinHandle<()>>,
    commands: Option<Sender<Command>>,
    published: Arc<Mutex<Option<Published>>>,
    dropped: Arc<AtomicU32>,
    /// `AudioState::last_tap_time` last seen, as bits: a change is a new tap.
    last_tap: AtomicU64,
    /// The counters of the analyses before the last restart: each restart
    /// starts its own at 0, and read on top of these they never go back.
    carried: Counters,
    /// When a start was last asked for, failed or not; `None` once stopped.
    /// While set, a second with nothing published is a stall (`stalled`).
    started: Option<Instant>,
}

/// The analysis's counters (beats, downbeats, each source's onsets).
#[derive(Clone, Copy, Default)]
struct Counters {
    beats: u32,
    downbeats: u32,
    onsets: [u32; 6],
}

/// A snapshot published longer ago than this is a dead or stalled analysis
/// thread's, and reads as stopped. A busy one publishes every frame, however
/// far behind its audio (a full queue is a second behind).
const STALE: Duration = Duration::from_secs(1);

impl AudioAnalyzer {
    pub fn new() -> Self {
        Self {
            stream: None,
            running: Arc::new(AtomicBool::new(false)),
            stream_error: Arc::new(AtomicU8::new(0)),
            output: Arc::new(AudioOutput::new(DEFAULT_FFT_SIZE)),
            config: Arc::new(AudioConfig::new()),
            fft_size: DEFAULT_FFT_SIZE,
            sample_rate: 48000.0,
            thread: None,
            commands: None,
            published: Arc::new(Mutex::new(None)),
            dropped: Arc::new(AtomicU32::new(0)),
            last_tap: AtomicU64::new(0.0f64.to_bits()),
            carried: Counters::default(),
            started: None,
        }
    }

    /// Published within [`STALE`]: audio is flowing (silence included).
    pub fn publishing(&self) -> bool {
        let published = self.published.lock().ok().and_then(|p| *p);
        published.is_some_and(|p| p.stamped.elapsed() <= STALE)
    }

    /// Asked to run, but nothing published for [`STALE`]: a stream that
    /// stopped with no error to say so (an ALSA restart that failed, a
    /// removed device's untimed wait), a dead analysis thread, or a start
    /// that failed. Silence still publishes, so a running input never reads
    /// stalled; a start gets a second's grace (#398).
    pub fn stalled(&self) -> bool {
        let Some(started) = self.started else {
            return false;
        };
        let published = self.published.lock().ok().and_then(|p| *p);
        started.elapsed() > STALE && published.is_none_or(|p| p.stamped.elapsed() > STALE)
    }

    /// Whether the input stream reported an error since the last call that
    /// ended it, so it needs starting again (and clears it). Any error is
    /// logged here, on the caller's thread: the stream's callback runs on the
    /// OS audio thread, where it can't (#342). An overrun, a reroute or a
    /// refused real-time priority leave the stream running, and cpal says so:
    /// restarting for them reset the beat grid on every CPU spike (#379).
    pub fn take_stream_ended(&self) -> bool {
        let code = self.stream_error.swap(0, Ordering::Relaxed);
        if code == 0 {
            return false;
        }
        match STREAM_ERRORS.get(code as usize - 1) {
            // Sustained overruns would log every frame.
            Some(cpal::ErrorKind::Xrun) => {
                log::debug!("[Audio] the input stream reported an overrun");
                false
            }
            // A reroute can move a default-device stream to another mic.
            Some(&kind) if device::leaves_stream_running(kind) => {
                log::info!("[Audio] the input stream reported {kind:?}; still running");
                false
            }
            Some(kind) => {
                log::warn!("[Audio] the input stream reported {kind:?}");
                true
            }
            None => {
                log::warn!("[Audio] the input stream reported an unknown error");
                true
            }
        }
    }

    pub fn fft_size(&self) -> usize {
        self.fft_size
    }

    /// Takes effect the next time the stream is started. A size not in
    /// [`FFT_SIZES`] is ignored (the REST API passes one through unchecked);
    /// returns whether it was taken.
    pub fn set_fft_size(&mut self, size: usize) -> bool {
        let ok = FFT_SIZES.contains(&size);
        if ok {
            self.fft_size = size;
        } else {
            log::warn!("[Audio] ignoring FFT size {size} (valid: {FFT_SIZES:?})");
        }
        ok
    }

    pub fn start(&mut self) -> anyhow::Result<String> {
        self.start_with_device(None)
    }

    /// Returns the actual device name that was opened.
    pub fn start_with_device(&mut self, device_name: Option<&str>) -> anyhow::Result<String> {
        log::info!(
            "[Audio] start_with_device: {:?}, fft_size: {}",
            device_name,
            self.fft_size
        );
        self.halt();
        self.started = Some(Instant::now());
        self.running = Arc::new(AtomicBool::new(false));
        self.output = Arc::new(AudioOutput::new(self.fft_size));
        self.stream_error = Arc::new(AtomicU8::new(0));
        self.published = Arc::new(Mutex::new(None));

        let host = cpal::default_host();

        let device = match device_name {
            Some(name) => host
                .input_devices()?
                .find(|d| {
                    d.description()
                        .map(|desc| desc.name() == name)
                        .unwrap_or(false)
                })
                .ok_or_else(|| anyhow::anyhow!("Audio device '{}' not found", name))?,
            None => host
                .default_input_device()
                .ok_or_else(|| anyhow::anyhow!("No default input device"))?,
        };

        let actual_name = device.description()?.name().to_string();
        let config = device.default_input_config()?;
        let sample_rate = config.sample_rate() as f32;
        self.sample_rate = sample_rate;
        let fft_size = self.fft_size;
        // ~1 s of mono: the analysis thread would have to stall that long to drop.
        let queue = Arc::new(ArrayQueue::new((sample_rate as usize).max(4096)));

        let format = config.sample_format();
        let (q, d, r, e) = (
            Arc::clone(&queue),
            Arc::clone(&self.dropped),
            Arc::clone(&self.running),
            Arc::clone(&self.stream_error),
        );
        let stream = match format {
            cpal::SampleFormat::F32 => build_stream::<f32>(&device, config.into(), q, d, r, e)?,
            cpal::SampleFormat::F64 => build_stream::<f64>(&device, config.into(), q, d, r, e)?,
            cpal::SampleFormat::I8 => build_stream::<i8>(&device, config.into(), q, d, r, e)?,
            cpal::SampleFormat::I16 => build_stream::<i16>(&device, config.into(), q, d, r, e)?,
            cpal::SampleFormat::I24 => {
                build_stream::<cpal::I24>(&device, config.into(), q, d, r, e)?
            }
            cpal::SampleFormat::I32 => build_stream::<i32>(&device, config.into(), q, d, r, e)?,
            cpal::SampleFormat::I64 => build_stream::<i64>(&device, config.into(), q, d, r, e)?,
            cpal::SampleFormat::U8 => build_stream::<u8>(&device, config.into(), q, d, r, e)?,
            cpal::SampleFormat::U16 => build_stream::<u16>(&device, config.into(), q, d, r, e)?,
            cpal::SampleFormat::U24 => {
                build_stream::<cpal::U24>(&device, config.into(), q, d, r, e)?
            }
            cpal::SampleFormat::U32 => build_stream::<u32>(&device, config.into(), q, d, r, e)?,
            cpal::SampleFormat::U64 => build_stream::<u64>(&device, config.into(), q, d, r, e)?,
            _ => return Err(anyhow::anyhow!("Unsupported sample format")),
        };

        stream.play()?;
        self.running.store(true, Ordering::Release);
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = AnalysisThread {
            sample_rate,
            fft_size,
            queue,
            running: Arc::clone(&self.running),
            output: Arc::clone(&self.output),
            config: Arc::clone(&self.config),
            published: Arc::clone(&self.published),
            commands: rx,
        }
        .spawn();
        match thread {
            Ok(t) => self.thread = Some(t),
            Err(e) => {
                self.running.store(false, Ordering::Release);
                return Err(e.into());
            }
        }
        self.commands = Some(tx);
        self.stream = Some(stream);
        // The grace runs from the stream playing, not from the ask: opening a
        // device can itself take a second (a Bluetooth mic changing profile).
        self.started = Some(Instant::now());
        log::info!(
            "Audio analyzer started (device: {}, fft: {})",
            actual_name,
            fft_size
        );
        Ok(actual_name)
    }

    pub fn stop(&mut self) {
        self.halt();
        self.started = None;
        // An error waiting from before isn't a reason to reopen what was
        // stopped on purpose.
        self.stream_error.store(0, Ordering::Relaxed);
        self.output.reset();
        log::info!("Audio analyzer stopped");
    }

    /// Stop the stream, then the analysis thread, and wait for it.
    fn halt(&mut self) {
        self.running.store(false, Ordering::Release);
        self.stream = None;
        self.commands = None;
        if let Some(t) = self.thread.take()
            && t.join().is_err()
        {
            log::error!("[Audio] the analysis thread panicked");
        }
        if let Ok(mut p) = self.published.lock()
            && let Some(last) = p.take()
        {
            let (c, s) = (&mut self.carried, last.snapshot);
            c.beats = c.beats.wrapping_add(s.grid.beats);
            c.downbeats = c.downbeats.wrapping_add(s.grid.downbeats);
            for (c, s) in c.onsets.iter_mut().zip(&s.sources) {
                *c = c.wrapping_add(s.onsets);
            }
        }
    }

    /// A beat-tracker override (tap, resync, ×2, ÷2, lock, downbeat-now),
    /// applied on the analysis thread. Ignored while the analyser is stopped.
    pub fn command(&self, cmd: Command) {
        if let Some(tx) = &self.commands {
            let _ = tx.send(cmd);
        }
    }

    /// Samples the audio callback had to drop because the analysis thread fell
    /// a second behind. Should stay 0.
    pub fn dropped_samples(&self) -> u32 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// Write the beat tracker's latest grid and per-source signals into
    /// `audio`, with the beat phase projected to now, and hand it any tap made
    /// since the last call (the shared `AudioState::tap` estimator sets the
    /// tempo; the tracker takes the beat, and holds the tempo once there is
    /// one).
    ///
    /// `audio.beat` is true when the beat counter moved since the last call,
    /// at any confidence (see `AudioState::beat`). When the grid or the
    /// analyser stops, `audio.bpm` keeps the last tempo
    /// so tempo-synced LFOs carry on, and `tempo_confidence` reads 0. A
    /// snapshot more than a second old (a dead or stalled analysis thread)
    /// reads as stopped. The counters carry across restarts, so they never go
    /// back.
    pub fn read_grid(&self, audio: &mut AudioState) {
        let fresh = |p: &Published| p.stamped.elapsed() < STALE;
        let published = self.published.lock().ok().and_then(|p| *p).filter(fresh);
        let tap = audio.last_tap_time.to_bits();
        if self.last_tap.swap(tap, Ordering::Relaxed) != tap {
            // A tap carries its own time, not this call's (#337): where it
            // fell in the analysis's frames, from when the snapshot's audio
            // was captured. One made while the analysis was off is stale.
            let age = epoch_now() - audio.last_tap_time;
            if age < TAP_STALE {
                // A clock stepped back since the tap: take it as now.
                let age = age.max(0.0);
                let tempo =
                    (audio.tap_times.len() >= rustjay_core::tap::MIN_TAPS).then_some(audio.bpm);
                let frame = published.map(|p| {
                    p.snapshot.frame as f64 + (p.at.elapsed().as_secs_f64() - age) * FPS as f64
                });
                self.command(Command::Tap { tempo, frame });
            }
        }
        let Some(p) = published else {
            // Stopped, not started yet, or the thread died: no beat, no grid;
            // the tempo stays. No bands either, as `stop` does (a dead thread
            // left them as they were).
            self.output.reset();
            // No level either, as `stop` zeroes the bands (the onset counts
            // stay: they only ever count up).
            audio.beat = false;
            audio.tempo_confidence = 0.0;
            audio.tempo_locked = false;
            audio.tempo_hand_locked = false;
            audio.source_levels = [0.0; 6];
            return;
        };
        let (g, c) = (p.snapshot.grid, self.carried);
        let beats = g.beats.wrapping_add(c.beats);
        audio.beat = beats != audio.beats;
        audio.beats = beats;
        audio.downbeats = g.downbeats.wrapping_add(c.downbeats);
        audio.beat_in_bar = g.beat_in_bar;
        audio.tempo_confidence = g.confidence;
        audio.tempo_locked = g.locked;
        audio.tempo_hand_locked = g.hand_locked;
        if g.bpm > 0.0 {
            audio.bpm = g.bpm;
            let ahead = p.at.elapsed().as_secs_f32() * g.bpm / 60.0;
            audio.beat_phase = (g.phase + ahead).fract();
        }
        for (i, src) in p.snapshot.sources.iter().enumerate() {
            audio.source_levels[i] = src.level;
            audio.source_onsets[i] = src.onsets.wrapping_add(c.onsets[i]);
        }
    }

    /// Latest 8-band FFT magnitudes (0–1).
    pub fn get_fft(&self) -> [f32; 8] {
        std::array::from_fn(|i| f32::from_bits(self.output.fft[i].load(Ordering::Relaxed)))
    }

    /// Fill `buf` with the full per-bin FFT spectrum (0–1). Zero-allocation hot path.
    pub fn get_spectrum_into(&self, buf: &mut Vec<f32>) {
        buf.clear();
        buf.extend(
            self.output
                .spectrum
                .iter()
                .map(|s| f32::from_bits(s.load(Ordering::Relaxed))),
        );
    }

    /// Full per-bin FFT spectrum (0–1). Allocates; prefer [`get_spectrum_into`](Self::get_spectrum_into) on the hot path.
    pub fn get_spectrum(&self) -> Vec<f32> {
        let mut buf = Vec::new();
        self.get_spectrum_into(&mut buf);
        buf
    }

    pub fn sample_rate(&self) -> f32 {
        self.sample_rate
    }

    /// Current overall volume (0–1).
    pub fn get_volume(&self) -> f32 {
        f32::from_bits(self.output.volume.load(Ordering::Relaxed))
    }

    pub fn set_amplitude(&self, v: f32) {
        self.config.amplitude.store(v.to_bits(), Ordering::Relaxed);
    }
    /// Set smoothing factor for FFT output (0–0.99).
    pub fn set_smoothing(&self, v: f32) {
        self.config
            .smoothing
            .store(v.clamp(0.0, 0.99).to_bits(), Ordering::Relaxed);
    }
    pub fn get_normalize(&self) -> bool {
        self.config.normalize.load(Ordering::Relaxed)
    }
    pub fn set_normalize(&self, v: bool) {
        self.config.normalize.store(v, Ordering::Relaxed);
    }
    pub fn get_pink_noise_shaping(&self) -> bool {
        self.config.pink_noise_shaping.load(Ordering::Relaxed)
    }
    pub fn set_pink_noise_shaping(&self, v: bool) {
        self.config.pink_noise_shaping.store(v, Ordering::Relaxed);
    }
    /// Run the beat tracker on the learned activation (`analysis::Activation::Model`)
    /// instead of the DSP's flux. Kept across restarts; the analysis thread
    /// loads the model when it's switched on.
    pub fn set_model(&self, on: bool) {
        self.config.model.store(on, Ordering::Relaxed);
    }
    /// Take the Kick, Snare, Hats and Bass onsets from the learned model's
    /// heads (`analysis::Analysis::set_onset_model`), whatever the tracker
    /// reads. Kept across restarts; the analysis thread loads the model when
    /// either is on (about 2% of a core on an M-series Mac).
    pub fn set_onset_model(&self, on: bool) {
        self.config.onset_model.store(on, Ordering::Relaxed);
    }
}

impl Default for AudioAnalyzer {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AudioAnalyzer {
    fn drop(&mut self) {
        self.stop();
    }
}

pub use routing::AudioRoutingState;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::{Grid, Snapshot};
    use std::time::Instant;

    fn publish(a: &AudioAnalyzer, grid: Grid) {
        let snapshot = Snapshot {
            grid,
            ..Snapshot::default()
        };
        *a.published.lock().unwrap() = Some(Published {
            snapshot,
            at: Instant::now(),
            stamped: Instant::now(),
        });
    }

    /// Published now, its audio captured at `at`.
    fn publish_at(a: &AudioAnalyzer, snapshot: Snapshot, at: Instant) {
        let stamped = Instant::now();
        *a.published.lock().unwrap() = Some(Published {
            snapshot,
            at,
            stamped,
        });
    }

    /// The phase is projected from when the frame's audio was captured to
    /// now: a quarter beat ago at a quarter of the way reads halfway (#338).
    #[test]
    fn read_grid_projects_the_phase_to_now() {
        let a = AudioAnalyzer::new();
        let mut audio = AudioState::default();
        let grid = Grid {
            bpm: 120.0,
            confidence: 0.9,
            phase: 0.25,
            ..Grid::default()
        };
        let quarter_beat = Duration::from_millis(125);
        let snapshot = Snapshot {
            grid,
            ..Snapshot::default()
        };
        publish_at(&a, snapshot, Instant::now() - quarter_beat);
        a.read_grid(&mut audio);
        assert!(
            (audio.beat_phase - 0.5).abs() < 0.05,
            "phase {}",
            audio.beat_phase
        );
    }

    /// A restart starts the analysis's counters at 0: read on top of the
    /// last run's they never go back, so a restart doesn't fire `beat`. A
    /// snapshot a dead thread left behind reads as stopped (#340).
    #[test]
    fn counters_survive_a_restart_and_a_stale_snapshot_reads_stopped() {
        let mut a = AudioAnalyzer::new();
        let mut audio = AudioState::default();
        let mut snapshot = Snapshot {
            grid: Grid {
                bpm: 128.0,
                confidence: 0.9,
                beats: 500,
                downbeats: 125,
                ..Grid::default()
            },
            ..Snapshot::default()
        };
        for (i, s) in snapshot.sources.iter_mut().enumerate() {
            s.onsets = 900 + i as u32;
        }
        publish_at(&a, snapshot, Instant::now());
        a.read_grid(&mut audio);
        assert_eq!((audio.beats, audio.source_onsets[0]), (500, 900));

        a.halt();
        let mut fresh = Snapshot {
            grid: Grid {
                bpm: 128.0,
                confidence: 0.9,
                ..Grid::default()
            },
            ..Snapshot::default()
        };
        publish_at(&a, fresh, Instant::now());
        a.read_grid(&mut audio);
        assert!(!audio.beat, "a restart isn't a beat");
        assert_eq!((audio.beats, audio.downbeats), (500, 125));
        assert_eq!(audio.source_onsets, [900, 901, 902, 903, 904, 905]);
        fresh.grid.beats = 1;
        fresh.sources[0].onsets = 1;
        publish_at(&a, fresh, Instant::now());
        a.read_grid(&mut audio);
        assert!(audio.beat);
        assert_eq!((audio.beats, audio.source_onsets[0]), (501, 901));

        // A busy thread: its audio a full queue (a second) behind, but
        // published now. It's alive.
        fresh.grid.beats = 2;
        publish_at(&a, fresh, Instant::now() - STALE);
        a.read_grid(&mut audio);
        assert!(audio.beat && audio.tempo_confidence > 0.0, "a busy thread");

        // A dead one: nothing published for longer than STALE. Its bands go too.
        a.output.fft[0].store(0.5f32.to_bits(), Ordering::Relaxed);
        let long_ago = Instant::now() - 2 * STALE;
        fresh.grid.beats = 3;
        *a.published.lock().unwrap() = Some(Published {
            snapshot: fresh,
            at: long_ago,
            stamped: long_ago,
        });
        a.read_grid(&mut audio);
        assert!(
            !audio.beat && audio.tempo_confidence == 0.0,
            "a dead thread's snapshot: {} {}",
            audio.beat,
            audio.tempo_confidence
        );
        assert_eq!(a.get_fft()[0], 0.0, "a dead thread's bands");
    }

    /// Asked to run with nothing published for a second is a stall, which
    /// the engine restarts on; silence still publishes, a start gets a
    /// second's grace, and a stopped analyser never stalls (#398).
    #[test]
    fn a_second_with_nothing_published_is_a_stall() {
        let mut a = AudioAnalyzer::new();
        assert!(!a.stalled(), "never started");
        let ago = |secs: f32| Instant::now() - Duration::from_secs_f32(secs);
        a.started = Some(ago(0.2));
        assert!(!a.stalled(), "a start's grace");
        assert!(!a.publishing(), "but nothing flowing yet");
        a.started = Some(ago(3.0));
        assert!(
            a.stalled(),
            "a start that never published (it failed, or died)"
        );
        let publish = |a: &AudioAnalyzer, stamped| {
            *a.published.lock().unwrap() = Some(Published {
                snapshot: Snapshot::default(),
                at: stamped,
                stamped,
            })
        };
        publish(&a, Instant::now());
        assert!(
            !a.stalled() && a.publishing(),
            "publishing, silence included"
        );
        publish(&a, ago(1.5));
        assert!(a.stalled() && !a.publishing(), "published, then stopped");
        a.stop();
        assert!(!a.stalled(), "stopped on purpose");
        a.stream_error.store(
            device::error_code(cpal::ErrorKind::DeviceNotAvailable),
            Ordering::Relaxed,
        );
        a.stop();
        assert!(
            !a.take_stream_ended(),
            "no restart for an error from before a stop"
        );
        // A start that fails (no such device) is watched too, so it's
        // retried: the mic that comes back after an unplug (#398 case 3).
        assert!(
            a.start_with_device(Some("no such device, rustjay test"))
                .is_err()
        );
        a.started = a.started.map(|_| ago(3.0));
        assert!(a.stalled(), "a failed start is watched");
    }

    /// The stream's error is taken once, with its kind (logged there), and
    /// only one that ends the stream asks for a restart: an overrun doesn't
    /// (#379).
    #[test]
    fn a_stream_error_is_taken_once() {
        let a = AudioAnalyzer::new();
        assert!(!a.take_stream_ended());
        // Reported as the stream's error callback reports them.
        let report = |kind| device::report_error(&a.stream_error, kind);
        report(cpal::ErrorKind::DeviceNotAvailable);
        assert!(a.take_stream_ended());
        assert!(!a.take_stream_ended(), "taken");
        let running = [
            cpal::ErrorKind::Xrun,
            cpal::ErrorKind::DeviceChanged,
            cpal::ErrorKind::RealtimeDenied,
        ];
        for kind in STREAM_ERRORS {
            report(kind);
            let ends = !running.contains(&kind);
            assert_eq!(
                a.take_stream_ended(),
                ends,
                "{kind:?} ends the stream: {ends}"
            );
        }
        // An overrun after an error that ended the stream, before it's taken,
        // doesn't hide it.
        for fatal in [
            cpal::ErrorKind::DeviceNotAvailable,
            cpal::ErrorKind::StreamInvalidated,
        ] {
            report(fatal);
            report(cpal::ErrorKind::Xrun);
            assert!(a.take_stream_ended(), "{fatal:?} then an overrun");
        }
        // And a waiting overrun doesn't keep out a later error that ends it.
        report(cpal::ErrorKind::Xrun);
        report(cpal::ErrorKind::DeviceNotAvailable);
        assert!(a.take_stream_ended(), "an overrun then DeviceNotAvailable");
        a.stream_error.store(u8::MAX, Ordering::Relaxed);
        assert!(a.take_stream_ended(), "an unknown error ends it");
        assert_eq!(
            STREAM_ERRORS[device::error_code(cpal::ErrorKind::Xrun) as usize - 1],
            cpal::ErrorKind::Xrun
        );
    }

    /// A tap carries where it fell in the analysis's frames, not when
    /// `read_grid` saw it; one made long before (analysis off) is dropped
    /// (#337).
    #[test]
    fn a_tap_carries_its_own_time() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut a = AudioAnalyzer::new();
        a.commands = Some(tx);
        let mut audio = AudioState::default();
        // Frame 1000's audio was captured 100 ms ago; the tap was 30 ms ago:
        // 70 ms, 7 frames, after it.
        let snapshot = Snapshot {
            frame: 1000,
            grid: Grid {
                bpm: 120.0,
                confidence: 0.9,
                ..Grid::default()
            },
            ..Snapshot::default()
        };
        publish_at(&a, snapshot, Instant::now() - Duration::from_millis(100));
        audio.tap(epoch_now() - 0.03);
        a.read_grid(&mut audio);
        let Ok(Command::Tap { frame: Some(f), .. }) = rx.try_recv() else {
            panic!("no tap with a frame");
        };
        assert!((f - 1007.0).abs() < 1.0, "tap at frame {f}");

        audio.tap(epoch_now() - 5.0);
        a.read_grid(&mut audio);
        assert!(rx.try_recv().is_err(), "a 5 s old tap is dropped");

        // The clock stepped back a minute since the tap: it's now, 10 frames
        // after frame 1000's audio.
        audio.tap(epoch_now() + 60.0);
        a.read_grid(&mut audio);
        let Ok(Command::Tap { frame: Some(f), .. }) = rx.try_recv() else {
            panic!("no tap with a frame");
        };
        assert!(
            (f - 1010.0).abs() < 1.0,
            "a tap from the future at frame {f}"
        );
    }

    #[test]
    fn only_a_listed_fft_size_is_taken() {
        // The REST API passes the size through unchecked; 0 never fills a frame.
        let mut a = AudioAnalyzer::new();
        for bad in [0, 1000, usize::MAX] {
            assert!(!a.set_fft_size(bad));
            assert_eq!(a.fft_size(), DEFAULT_FFT_SIZE, "{bad}");
        }
        assert!(a.set_fft_size(2048));
        assert_eq!(a.fft_size(), 2048);
    }

    #[test]
    fn read_grid_forwards_taps_and_reports_the_grid() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut a = AudioAnalyzer::new();
        a.commands = Some(tx);
        let mut audio = AudioState::default();

        // Taps go through the shared estimator, then to the tracker: the beat
        // at once, the tempo once there are enough taps. Nothing's published
        // yet, so a tap is "now".
        let now = epoch_now();
        for (i, t) in [-1.5, -1.0, -0.5, 0.0].into_iter().enumerate() {
            audio.tap(now + t);
            a.read_grid(&mut audio);
            let want = if i + 1 >= rustjay_core::tap::MIN_TAPS {
                Some(120.0)
            } else {
                None
            };
            let tap = Command::Tap {
                tempo: want,
                frame: None,
            };
            assert_eq!(rx.try_recv(), Ok(tap), "tap {i}");
        }
        a.read_grid(&mut audio);
        assert!(rx.try_recv().is_err(), "no tap, no command");

        let grid = Grid {
            bpm: 128.0,
            confidence: 0.9,
            phase: 0.25,
            beats: 7,
            ..Grid::default()
        };
        publish(&a, grid);
        a.read_grid(&mut audio);
        assert!(audio.beat && audio.beats == 7 && audio.bpm == 128.0);
        assert!(
            audio.beat_phase >= 0.25 && audio.beat_phase < 0.5,
            "{}",
            audio.beat_phase
        );
        a.read_grid(&mut audio);
        assert!(!audio.beat, "the same count isn't a new beat");

        // The grid stops: the tempo stays for the LFOs, the confidence goes.
        publish(
            &a,
            Grid {
                beats: 7,
                ..Grid::default()
            },
        );
        a.read_grid(&mut audio);
        assert_eq!((audio.bpm, audio.tempo_confidence), (128.0, 0.0));

        // Stopped, or the device lost, on a beat: nothing is published, and
        // the beat mustn't stay lit.
        publish(
            &a,
            Grid {
                bpm: 128.0,
                confidence: 0.9,
                locked: true,
                hand_locked: true,
                beats: 8,
                ..Grid::default()
            },
        );
        a.read_grid(&mut audio);
        assert!(audio.beat && audio.tempo_hand_locked);
        audio.source_levels = [0.8; 6];
        a.halt();
        a.read_grid(&mut audio);
        assert!(!audio.beat && !audio.tempo_locked && audio.tempo_confidence == 0.0);
        assert!(!audio.tempo_hand_locked);
        assert_eq!(
            audio.source_levels, [0.0; 6],
            "a stopped analyser's levels fall"
        );
        assert_eq!(audio.bpm, 128.0, "the tempo stays for the LFOs");
    }
}
