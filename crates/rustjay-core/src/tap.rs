//! Tap tempo, shared by every way a tap arrives: the GUI's TAP buttons,
//! ⌘B / Ctrl+B, and the web, REST and OSC commands. Each used to carry its own
//! copy, and they disagreed (two taps or four, clamped or not).

use std::time::{SystemTime, UNIX_EPOCH};

use crate::lfo::BEAT_DIVISIONS;
use crate::modulation::{ModulationEngine, ModulationSource};
use crate::state::AudioState;

/// Taps further apart than this, in seconds, start a new count.
pub const RESET_GAP: f64 = 2.0;
/// Taps before the tempo changes: three intervals to average.
pub const MIN_TAPS: usize = 4;
/// The tempo follows this many recent taps.
const AVERAGED: usize = 8;

impl AudioState {
    /// Records a tap at `now` (seconds), sets the tempo from the recent taps
    /// once there are [`MIN_TAPS`], and returns which beat of the count this
    /// tap is: 0 on the first. Hand that to [`ModulationEngine::align_to_tap`].
    pub fn tap(&mut self, now: f64) -> u32 {
        if now - self.last_tap_time > RESET_GAP {
            self.tap_times.clear();
        }
        // ponytail: the count keeps every tap until a pause, so it can number
        // the beat; a long tapping run holds a few hundred bytes.
        self.tap_times.push(now);
        self.last_tap_time = now;
        self.beat_phase = 0.0;
        let taps = self.tap_times.len();
        let recent = &self.tap_times[taps.saturating_sub(AVERAGED)..];
        if taps >= MIN_TAPS {
            let interval = (now - recent[0]) / (recent.len() - 1) as f64;
            // Under 0.1 s apart is a bounce or a held key, not a tempo.
            if interval > 0.1 {
                self.bpm = (60.0 / interval) as f32;
            }
            self.tap_tempo_info = format!("{:.1} BPM ({taps} taps)", self.bpm);
        } else {
            self.tap_tempo_info = format!("Tap {} more…", MIN_TAPS - taps);
        }
        (taps - 1) as u32
    }

    /// [`tap`](Self::tap) now, on the wall clock `last_tap_time` has always used.
    pub fn tap_now(&mut self) -> u32 {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        self.tap(now)
    }
}

impl ModulationEngine {
    /// Moves LFOs onto a tap's `beat` (from [`AudioState::tap`]), so they
    /// follow the taps. A tempo-synced LFO lands where that beat falls in its
    /// cycle; a free-running one restarts on the first tap only.
    pub fn align_to_tap(&mut self, beat: u32) {
        for entry in &mut self.sources {
            let ModulationSource::LFO {
                phase,
                last_beat_phase,
                tempo_sync,
                division,
                ..
            } = &mut entry.source
            else {
                continue;
            };
            if *tempo_sync {
                let beats = BEAT_DIVISIONS[(*division).min(BEAT_DIVISIONS.len() - 1)];
                *phase = (beat as f32 / beats).fract();
            } else if beat == 0 {
                *phase = 0.0;
            } else {
                continue;
            }
            *last_beat_phase = 0.0;
        }
    }
}
