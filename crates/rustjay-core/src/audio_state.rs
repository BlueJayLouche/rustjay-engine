//! The audio analysis state: FFT bands, the beat tracker's grid, per-source
//! signals, tap tempo. Split from `state.rs` by concern.

/// Audio tempo confidence at which the beat tracker's phase is steady enough
/// to snap tempo-synced LFOs to (see [`crate::EngineState::stable_beat_phase`]).
pub const STABLE_CONFIDENCE: f32 = 0.6;

/// The beat tracker's buttons as parameter paths (and names), for MIDI learn,
/// OSC (`/rustjay/<path>`) and the web remote. Each presses when its value
/// rises past 0.5: a note-on, a CC crossing the middle, or 1 then 0 over OSC.
/// Lock toggles the hand lock.
pub const TRACKER_BUTTONS: [(&str, &str); 6] = [
    ("audio/tempo_lock", "Tempo Lock"),
    ("audio/tempo_double", "Tempo ×2"),
    ("audio/tempo_half", "Tempo ÷2"),
    ("audio/resync", "Beat Sync"),
    ("audio/downbeat_now", "Downbeat Now"),
    ("audio/tap", "Tap Tempo"),
];

/// The OSC address of each of [`TRACKER_BUTTONS`], in order.
pub const TRACKER_BUTTON_OSC: [&str; 6] = [
    "/rustjay/audio/tempo_lock",
    "/rustjay/audio/tempo_double",
    "/rustjay/audio/tempo_half",
    "/rustjay/audio/resync",
    "/rustjay/audio/downbeat_now",
    "/rustjay/audio/tap",
];

/// Commands sent to the audio subsystem.
#[derive(Debug, Clone, PartialEq, Default)]
pub enum AudioCommand {
    #[default]
    None,
    Start,
    Stop,
    RefreshDevices,
    SelectDevice(String),
    SetFftSize(usize),
    /// Hold the beat tracker's tempo (`true`), or follow the music again.
    Lock(bool),
    /// Double the beat tracker's tempo.
    DoubleTempo,
    /// Halve the beat tracker's tempo.
    HalveTempo,
    /// The beat is now.
    Resync,
    /// The nearest beat is the 1.
    DownbeatNow,
}

/// The steady clock as modulation triggers read it.
impl crate::EngineState {
    /// The steady clock for a Beat trigger: which one, its phase through
    /// one beat ([`Self::stable_beat_phase`], but per beat for Link, whose
    /// phase runs through its quantum), and the audio tracker's beat count.
    /// `None` without a steady clock.
    pub fn stable_beat(&self) -> Option<crate::modulation::SteadyBeat> {
        let phase = self.stable_beat_phase();
        let phase = match self.sync_source {
            crate::SyncSource::AbletonLink => (phase * self.link.quantum as f32).fract(),
            _ => phase,
        };
        phase.is_finite().then_some(crate::modulation::SteadyBeat {
            clock: self.sync_source,
            phase,
            count: (self.sync_source == crate::SyncSource::Audio).then_some(self.audio.beats),
        })
    }

    /// Takes `value` for `path` if it's one of [`TRACKER_BUTTONS`] (returns
    /// whether it was), and presses the button when the value rises past
    /// 0.5: queues its tracker command, or taps the tempo and aligns the LFOs
    /// to the tap.
    pub fn press_tracker_button(&mut self, path: &str, value: f32) -> bool {
        let Some(i) = TRACKER_BUTTONS.iter().position(|(p, _)| *p == path) else {
            return false;
        };
        let was = std::mem::replace(&mut self.audio.button_values[i], value);
        if value > 0.5 && was <= 0.5 {
            self.audio_command = match i {
                0 => AudioCommand::Lock(!self.audio.tempo_hand_locked),
                1 => AudioCommand::DoubleTempo,
                2 => AudioCommand::HalveTempo,
                3 => AudioCommand::Resync,
                4 => AudioCommand::DownbeatNow,
                _ => {
                    let beat = self.audio.tap_now();
                    let mut m = self.modulation.lock().unwrap_or_else(|e| e.into_inner());
                    m.align_to_tap(beat);
                    return true;
                }
            };
        }
        true
    }

    /// The audio tracker's downbeats so far, while it's the steady clock (as
    /// [`Self::stable_beat_phase`] reads it); otherwise `None`.
    pub fn stable_downbeats(&self) -> Option<u32> {
        let sure = self.audio.tempo_confidence >= STABLE_CONFIDENCE;
        (self.sync_source == crate::SyncSource::Audio && sure).then_some(self.audio.downbeats)
    }
}

/// Live state of the audio analysis subsystem.
#[derive(Debug, Clone)]
pub struct AudioState {
    /// Per-band FFT magnitudes (8 bands, 0–1).
    pub fft: [f32; 8],
    /// Full per-bin FFT spectrum (0–1, length = fft_size/2+1).
    pub spectrum: Vec<f32>,
    /// Overall volume level (0–1).
    pub volume: f32,
    /// True if a beat fell since the last frame. Fires on every beat of a
    /// running grid at any confidence, including bars with no beat in the
    /// music: up to 16 through a breakdown or a pause on a noisy input (longer
    /// on hum or a drone, #358), while `tempo_confidence` falls. Check that
    /// too for beats you need sure.
    pub beat: bool,
    /// Estimated beats-per-minute. Keeps the last tempo when the beat
    /// tracker's grid stops, so tempo-synced LFOs carry on.
    pub bpm: f32,
    /// Current position within a beat cycle (0–1).
    pub beat_phase: f32,
    /// Beats so far, from the beat tracker; compare with the last value seen.
    pub beats: u32,
    /// Downbeats so far, from the beat tracker.
    pub downbeats: u32,
    /// Position in the bar, 0 on the 1.
    pub beat_in_bar: u8,
    /// 0–1: how sure the beat tracker is of its tempo; 0 when its grid stops.
    pub tempo_confidence: f32,
    /// The tracker's tempo is held (by hand or auto-lock), not following.
    pub tempo_locked: bool,
    /// Held by hand (the Audio tab's LOCK, or a tapped tempo): only this
    /// hold lasts through silence.
    pub tempo_hand_locked: bool,
    /// Per source — Kick, Snare, Hats, Bass, Other, Mix — level 0–1.
    pub source_levels: [f32; 6],
    /// Per source, onsets so far; compare with the last value seen.
    pub source_onsets: [u32; 6],
    /// Each of [`TRACKER_BUTTONS`]' last value, to press on its rising edge.
    pub button_values: [f32; 6],
    /// The beat tracker runs on the learned activation (AUDIO_ML's model)
    /// instead of the DSP's flux. Saved in the config; off by default.
    pub model: bool,
    /// Kick, Snare, Hats and Bass onsets from the learned model's heads
    /// instead of the bands' flux, whatever the tracker reads. Saved in the
    /// config; off by default (the GLES2 path keeps it off).
    pub onset_model: bool,
    /// Whether audio analysis is active.
    pub enabled: bool,
    /// Input gain applied before FFT.
    pub amplitude: f32,
    /// Smoothing factor for FFT output (0–1).
    pub smoothing: f32,
    /// Name of the selected audio device, if any.
    pub selected_device: Option<String>,
    /// Names of all discovered audio devices.
    pub available_devices: Vec<String>,
    /// Whether automatic peak normalisation is enabled.
    pub normalize: bool,
    /// Whether pink-noise compensation shaping is enabled.
    pub pink_noise_shaping: bool,
    /// FFT window size (1024, 2048, 4096, or 8192).
    pub fft_size: usize,
    /// Sample rate of the audio stream in Hz.
    pub sample_rate: f32,
    /// Recent tap-tempo timestamps (seconds since epoch).
    pub tap_times: Vec<f64>,
    /// Timestamp of the most recent tap.
    pub last_tap_time: f64,
    /// Human-readable tap-tempo feedback message.
    pub tap_tempo_info: String,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            fft: [0.0; 8],
            spectrum: Vec::new(),
            volume: 0.0,
            beat: false,
            bpm: 120.0,
            beat_phase: 0.0,
            beats: 0,
            downbeats: 0,
            beat_in_bar: 0,
            tempo_confidence: 0.0,
            tempo_locked: false,
            tempo_hand_locked: false,
            source_levels: [0.0; 6],
            source_onsets: [0; 6],
            model: false,
            onset_model: false,
            button_values: [0.0; 6],
            enabled: true,
            amplitude: 1.0,
            smoothing: 0.5,
            selected_device: None,
            available_devices: Vec::new(),
            normalize: true,
            pink_noise_shaping: false,
            fft_size: 2048,
            sample_rate: 48000.0,
            tap_times: Vec::new(),
            last_tap_time: 0.0,
            tap_tempo_info: "Tap to set tempo".to_string(),
        }
    }
}
