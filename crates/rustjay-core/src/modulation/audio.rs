//! What the modulation engine reads from the audio analysis each frame: the
//! FFT, and the beat tracker's signals (AUDIO_ML M3) — each stem's level and
//! onsets, and the beats a trigger can fire on.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Audio analysis values for a single source, passed to the modulation engine.
///
/// Uses a borrowed FFT slice (S1) to avoid per-frame allocation.
#[derive(Debug, Clone, Copy, Default)]
pub struct AudioSourceValues<'a> {
    /// FFT magnitude data (one-sided spectrum).
    pub fft: &'a [f32],
    /// Overall audio level (RMS or peak).
    pub level: f32,
    /// Sample rate in Hz.
    pub sample_rate: f32,
    /// Each stem's level, 0–1, in [`Stem`] order (`AudioState::source_levels`).
    pub stems: [f32; 6],
    /// Each stem's onsets so far, in [`Stem`] order (`AudioState::source_onsets`).
    pub onsets: [u32; 6],
    /// The audio tracker's downbeats so far, while it's the steady clock (the
    /// Audio sync source, sure of its tempo); `None` otherwise.
    pub downbeats: Option<u32>,
}

impl<'a> AudioSourceValues<'a> {
    /// Compute energy in a frequency range from the FFT data.
    ///
    /// Returns a perceptually-scaled value in roughly 0.0–1.0 range
    /// suitable for driving modulation (dB-based mapping).
    pub fn energy_in_range(&self, freq_low: f32, freq_high: f32) -> f32 {
        if self.fft.is_empty() || self.sample_rate <= 0.0 {
            return 0.0;
        }
        let fft_size = self.fft.len() * 2;
        let bin_width = self.sample_rate / fft_size as f32;
        let bin_low =
            ((freq_low / bin_width).floor() as usize).min(self.fft.len().saturating_sub(1));
        let bin_high = ((freq_high / bin_width).ceil() as usize).min(self.fft.len());
        if bin_high <= bin_low {
            return 0.0;
        }
        let slice = &self.fft[bin_low..bin_high];
        let rms = (slice.iter().map(|v| v * v).sum::<f32>() / slice.len() as f32).sqrt();
        if rms < 1e-6 {
            return 0.0;
        }
        let db = 20.0 * rms.log10();
        ((db + 60.0) / 60.0).clamp(0.0, 1.0)
    }
}

/// The steady clock in one frame (`EngineState::stable_beat`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SteadyBeat {
    /// Which clock: one's phase says nothing about another's.
    pub clock: crate::SyncSource,
    /// Through the current beat, 0–1.
    pub phase: f32,
    /// The audio tracker's beats, counted as it places them. Exact, where
    /// its phase is projected between publishes and can wrap early.
    pub count: Option<u32>,
}

/// All audio source data for the current frame.
#[derive(Debug, Clone, Default)]
pub struct AudioValues<'a> {
    /// Per-source audio data, keyed by source id (`u32`).
    pub sources: HashMap<u32, AudioSourceValues<'a>>,
    /// The steady clock; `None` without one. Present with no audio source
    /// too: Link and ProDJ need no input.
    pub beat: Option<SteadyBeat>,
}

/// The sources alone, with no steady clock.
impl<'a> From<HashMap<u32, AudioSourceValues<'a>>> for AudioValues<'a> {
    fn from(sources: HashMap<u32, AudioSourceValues<'a>>) -> Self {
        Self {
            sources,
            beat: None,
        }
    }
}

impl<'a> AudioValues<'a> {
    /// Get the first/primary source's data (lowest id).
    pub fn primary(&self) -> Option<&AudioSourceValues<'a>> {
        self.sources
            .iter()
            .min_by_key(|(id, _)| **id)
            .map(|(_, v)| v)
    }
}

/// One of the analysis's sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Stem {
    #[default]
    Kick,
    Snare,
    Hats,
    Bass,
    Other,
    Mix,
}

impl Stem {
    pub const ALL: [Stem; 6] = [
        Stem::Kick,
        Stem::Snare,
        Stem::Hats,
        Stem::Bass,
        Stem::Other,
        Stem::Mix,
    ];

    pub fn name(self) -> &'static str {
        ["Kick", "Snare", "Hats", "Bass", "Other", "Mix"][self as usize]
    }
}

/// What fires an `AudioTrigger`, in place of its band's energy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TriggerSource {
    /// Each onset of a stem.
    Onset(Stem),
    /// Each beat of the steady clock: the one tempo-synced LFOs snap to (Link,
    /// ProDJ, or the audio tracker once it's sure). Without one, nothing.
    Beat,
    /// Each downbeat of the audio tracker, while it's the steady clock.
    Downbeat,
}

impl TriggerSource {
    pub fn name(self) -> String {
        match self {
            TriggerSource::Onset(s) => format!("{} onset", s.name()),
            TriggerSource::Beat => "Beat".into(),
            TriggerSource::Downbeat => "Downbeat".into(),
        }
    }

    /// Whether it fired since the last frame. `count` and `phase` keep what
    /// was seen then. A counter fires when it steps forward, so its first
    /// sight (a new trigger, a clock coming back) and a drop (the analyser
    /// restarting from 0) fire nothing; the beat fires when the steady
    /// clock's phase through the beat wraps.
    pub(crate) fn fired(
        self,
        values: Option<&AudioSourceValues<'_>>,
        beat: Option<SteadyBeat>,
        count: &mut Option<u32>,
        phase: &mut Option<SteadyBeat>,
    ) -> bool {
        let forward = |n: u32, c: u32| (1..=u32::MAX / 2).contains(&n.wrapping_sub(c));
        match self {
            TriggerSource::Beat => {
                let wrapped = match (beat, *phase) {
                    // The same clock as last frame: a switch between clocks,
                    // or one starting, isn't a beat (#373).
                    (Some(n), Some(p)) if n.clock == p.clock => match (n.count, p.count) {
                        (Some(c), Some(pc)) => forward(c, pc),
                        // Half a beat back, not any step back: jitter isn't a wrap.
                        _ => n.phase + 0.5 < p.phase,
                    },
                    _ => false,
                };
                *phase = beat;
                wrapped
            }
            TriggerSource::Onset(_) | TriggerSource::Downbeat => {
                let now = values.and_then(|v| match self {
                    TriggerSource::Onset(s) => Some(v.onsets[s as usize]),
                    _ => v.downbeats,
                });
                let moved = matches!((now, *count), (Some(n), Some(c)) if forward(n, c));
                *count = now;
                moved
            }
        }
    }
}

/// How long a hit while the gate is open closes it before opening it again.
/// ponytail: a fixed 40 ms, long enough for anything that reads it once a
/// render (vp404's pads, at 30 fps or more) to see the release. Modulation
/// ticks every event-loop pass, many to a render, so a one-tick gap was
/// never seen. A render slower than 25 fps could still miss it: pass the
/// render interval in if that matters.
const RETRIGGER_GAP: f32 = 0.04;

/// A trigger's hit: the gate opens for `hold`. A hit while it was open last
/// tick closes it for `RETRIGGER_GAP`, then opens it for the full hold, so
/// whatever reads it sees a new press: a pad on a busy snare, onsets faster
/// than the hold, got one press that never released. The gap rides on
/// `hold_left`, above `hold`; a hit during it leaves it be.
pub(crate) fn press(hold_left: &mut f32, hold: f32, was_open: bool) {
    if *hold_left > hold + GAP_EPS {
        return;
    }
    *hold_left = if was_open { hold + RETRIGGER_GAP } else { hold };
}

/// The gap's end, give or take float: ticks summing to 40 ms leave
/// `hold_left` a hair over `hold` (0.20000002), and the gap ran a tick long.
const GAP_EPS: f32 = 1e-4;

/// The gate: open while the hold runs, shut during a retrigger's gap.
pub(crate) fn gate(hold_left: f32, hold: f32) -> f32 {
    if hold_left > 0.0 && hold_left <= hold + GAP_EPS {
        1.0
    } else {
        0.0
    }
}

/// The audio sources the popups and the Modulation tab create.
impl super::ModulationSource {
    /// A trigger with the Modulation tab's defaults, firing on `source` (or
    /// its band's energy with `None`): a 0.1 s gate on each hit.
    pub fn audio_trigger(source: Option<TriggerSource>) -> Self {
        super::ModulationSource::AudioTrigger {
            band: crate::routing::FftBand::Bass,
            threshold: 1.3,
            hysteresis: 0.3,
            min_interval: 0.05,
            hold: 0.1,
            floor: 0.02,
            source,
            armed: true,
            since_fire: 0.0,
            hold_left: 0.0,
            average: 0.0,
            count_seen: None,
            phase_seen: None,
        }
    }

    /// One stem's level, smoothed as a band's is.
    pub fn audio_stem(stem: Stem) -> Self {
        super::ModulationSource::AudioStem {
            stem,
            gain: 1.0,
            smoothing: 0.6,
            attack: 0.0,
            enabled: true,
        }
    }
}

/// An envelope follower's next value: towards `raw`, at `attack` on the way
/// up and `release` on the way down (0 = at once, towards 1 = slower).
pub(crate) fn follow(prev: f32, raw: f32, attack: f32, release: f32) -> f32 {
    let alpha = 1.0 - if raw >= prev { attack } else { release };
    (prev + alpha * (raw - prev)).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn onsets(kick: u32) -> AudioSourceValues<'static> {
        AudioSourceValues {
            onsets: [kick, 0, 0, 0, 0, 0],
            ..Default::default()
        }
    }

    #[test]
    fn a_counter_fires_when_it_moves_and_not_on_first_sight() {
        let kick = TriggerSource::Onset(Stem::Kick);
        let (mut count, mut phase) = (None, None);
        let mut fired = |v: Option<&AudioSourceValues>| kick.fired(v, None, &mut count, &mut phase);
        assert!(!fired(Some(&onsets(40))), "first sight");
        assert!(!fired(Some(&onsets(40))));
        assert!(fired(Some(&onsets(41))));
        assert!(!fired(None), "no audio");
        assert!(!fired(Some(&onsets(45))), "back: first sight again");
        assert!(!fired(Some(&onsets(0))), "the analyser restarted from 0");
        assert!(fired(Some(&onsets(1))));
        assert!(!fired(Some(&onsets(u32::MAX))), "a jump back");
        assert!(fired(Some(&onsets(0))), "the counter wrapped: one step");

        let down = TriggerSource::Downbeat;
        let (mut count, mut phase) = (None, None);
        let at = |d: Option<u32>| AudioSourceValues {
            downbeats: d,
            ..Default::default()
        };
        assert!(!down.fired(Some(&at(Some(3))), None, &mut count, &mut phase));
        assert!(down.fired(Some(&at(Some(4))), None, &mut count, &mut phase));
        assert!(
            !down.fired(Some(&at(None)), None, &mut count, &mut phase),
            "not the clock"
        );
        assert!(
            !down.fired(Some(&at(Some(9))), None, &mut count, &mut phase),
            "the clock again"
        );
    }

    fn link(phase: f32) -> Option<SteadyBeat> {
        phase.is_finite().then_some(SteadyBeat {
            clock: crate::SyncSource::AbletonLink,
            phase,
            count: None,
        })
    }

    #[test]
    fn the_beat_fires_when_the_steady_phase_wraps() {
        let (mut count, mut phase) = (None, None);
        let mut fired = |p: f32| TriggerSource::Beat.fired(None, link(p), &mut count, &mut phase);
        assert!(!fired(0.8));
        assert!(!fired(0.95));
        assert!(fired(0.02));
        assert!(!fired(0.3));
        assert!(!fired(0.5));
        assert!(!fired(0.47), "jitter back isn't a wrap");
        assert!(!fired(f32::NAN), "no steady clock");
        assert!(!fired(0.1), "back: first sight");
        assert!(!fired(0.6));
        assert!(fired(0.05));
    }

    /// A switch between clocks jumps the phase, which isn't a beat; and the
    /// audio tracker's beats are counted, not read from its projected phase
    /// (#373).
    #[test]
    fn the_beat_follows_one_clock_and_counts_the_trackers_beats() {
        let (mut count, mut phase) = (None, None);
        let audio = |phase: f32, n: u32| {
            Some(SteadyBeat {
                clock: crate::SyncSource::Audio,
                phase,
                count: Some(n),
            })
        };
        let mut fired = |b| TriggerSource::Beat.fired(None, b, &mut count, &mut phase);
        assert!(!fired(link(0.8)));
        assert!(!fired(audio(0.1, 7)), "Link at 0.8 to the tracker at 0.1");
        assert!(!fired(audio(0.95, 7)));
        assert!(!fired(audio(0.02, 7)), "a projected wrap before the beat");
        assert!(fired(audio(0.05, 8)), "the beat");
        assert!(!fired(audio(0.1, 8)), "once");
        assert!(!fired(link(0.05)), "the tracker at 0.1 to Link at 0.05");
        assert!(!fired(audio(0.5, 3)), "the analyser restarted from 0");
    }

    fn values(v: AudioSourceValues<'_>) -> AudioValues<'_> {
        AudioValues {
            sources: HashMap::from([(0, v)]),
            ..Default::default()
        }
    }

    /// Onsets faster than the hold each press anew: the gate closes for a
    /// frame between them. A busy snare, every 0.1 s (the band's refractory)
    /// against the default 0.1 s hold, held a pad's one press for ever.
    #[test]
    fn each_onset_presses_anew_within_the_hold() {
        use crate::modulation::ModulationSource;
        // (frames between onsets, frame length, hold). The last runs the hold
        // out exactly on an onset's frame (all exact in binary): the gate was
        // open the frame before, so it still closes for one.
        for (every, dt, hold) in [
            (6, 1.0 / 60.0, 0.1),
            (4, 1.0 / 60.0, 0.1),
            (4, 0.03125, 0.125),
        ] {
            let mut trigger: ModulationSource = serde_json::from_str(&format!(
                r#"{{"AudioTrigger": {{"band": "Bass", "threshold": 1.3, "hysteresis": 0.3,
                    "min_interval": 0.05, "hold": {hold}, "source": {{"Onset": "Snare"}}}}}}"#
            ))
            .unwrap();
            let (mut snare, mut prev, mut presses) = (0u32, 0.0, 0);
            for frame in 0..600 {
                if frame % every == 0 {
                    snare += 1;
                }
                let v = AudioSourceValues {
                    onsets: [0, snare, 0, 0, 0, 0],
                    ..Default::default()
                };
                let out = trigger.calculate(0.0, dt, 120.0, f32::NAN, &values(v), 0.0);
                if out > 0.5 && prev <= 0.5 {
                    presses += 1;
                }
                prev = out;
            }
            // The first onset is first sight.
            let onsets = 600 / every - 1;
            assert_eq!(
                presses, onsets,
                "an onset every {every} frames of {dt} s, hold {hold} s"
            );
        }
    }

    /// As in the app: modulation ticks every event-loop pass, many to a
    /// render, and a pad reads its trigger once a render. Ticking at 1 kHz
    /// and read at 60 fps, a busy snare still shows the reader a press per
    /// snare: a one-tick gap fell between two renders and the pad never let
    /// go.
    #[test]
    fn a_reader_once_a_render_sees_each_press() {
        use crate::modulation::ModulationSource;
        let mut trigger: ModulationSource = serde_json::from_str(
            r#"{"AudioTrigger": {"band": "Bass", "threshold": 1.3, "hysteresis": 0.3,
                "min_interval": 0.05, "hold": 0.1, "source": {"Onset": "Snare"}}}"#,
        )
        .unwrap();
        let (mut snare, mut prev, mut presses) = (0u32, 0.0, 0);
        let mut next_render = 0.0;
        for tick in 0..10_000 {
            let t = tick as f32 * 0.001;
            if tick % 100 == 0 {
                snare += 1;
            }
            let v = AudioSourceValues {
                onsets: [0, snare, 0, 0, 0, 0],
                ..Default::default()
            };
            let out = trigger.calculate(0.0, 0.001, 120.0, f32::NAN, &values(v), 0.0);
            if t >= next_render {
                next_render += 1.0 / 60.0;
                if out > 0.5 && prev <= 0.5 {
                    presses += 1;
                }
                prev = out;
            }
        }
        assert_eq!(presses, snare - 1, "presses a 60 fps reader saw");
    }

    /// Through `ModulationSource::calculate`: a source fires the trigger's
    /// gate for `hold`, as the band did, and the band no longer does.
    #[test]
    fn a_sourced_trigger_opens_its_gate_on_each_onset() {
        use crate::modulation::ModulationSource;
        let mut trigger: ModulationSource = serde_json::from_str(
            r#"{"AudioTrigger": {"band": "Bass", "threshold": 1.3, "hysteresis": 0.3,
                "min_interval": 0.2, "hold": 0.1, "source": {"Onset": "Kick"}}}"#,
        )
        .unwrap();
        let loud = [1.0; 64];
        let mut gate = |kick: u32, dt: f32| {
            let v = AudioSourceValues {
                fft: &loud,
                sample_rate: 48000.0,
                ..onsets(kick)
            };
            trigger.calculate(0.0, dt, 120.0, f32::NAN, &values(v), 0.0)
        };
        // A loaded trigger waits `min_interval` before its first fire.
        assert_eq!(
            gate(7, 0.3),
            0.0,
            "first sight; a loud band alone fires nothing"
        );
        assert_eq!(gate(8, 0.01), 1.0, "an onset");
        assert_eq!(gate(8, 0.05), 1.0, "held");
        assert_eq!(gate(8, 0.06), 0.0, "hold over");
        assert_eq!(gate(9, 0.01), 0.0, "within min_interval of the last");
        assert_eq!(gate(10, 0.2), 1.0, "after it");
    }

    #[test]
    fn a_beat_trigger_follows_the_steady_clock() {
        use crate::modulation::ModulationSource;
        let mut trigger: ModulationSource = serde_json::from_str(
            r#"{"AudioTrigger": {"band": "Bass", "threshold": 1.3, "hysteresis": 0.3,
                "min_interval": 0.0, "hold": 0.015, "source": "Beat"}}"#,
        )
        .unwrap();
        // The per-beat phase (`AudioValues::beat`), not the LFOs' snap phase,
        // which for Link runs through a whole quantum: it wraps at 0.01 here
        // while the beat doesn't.
        let mut at = |phase: Option<f32>, lfo_phase: f32| {
            let v = AudioValues {
                beat: phase.and_then(link),
                ..Default::default()
            };
            trigger.calculate(0.0, 0.01, 120.0, lfo_phase, &v, 0.0)
        };
        assert_eq!(at(Some(0.9), 0.9), 0.0);
        assert_eq!(at(Some(0.01), 0.95), 1.0, "the beat wrapped");
        assert_eq!(at(None, 0.97), 1.0, "held through a lost clock");
        assert_eq!(
            at(Some(0.4), 0.01),
            0.0,
            "hold over; the LFO phase's wrap isn't a beat"
        );
    }

    /// Old data has no `source`: the band trigger, as it was. A stem source
    /// saves and loads, and follows its stem.
    #[test]
    fn old_triggers_load_as_bands_and_stems_round_trip() {
        use crate::modulation::ModulationSource;
        let old: ModulationSource = serde_json::from_str(
            r#"{"AudioTrigger": {"band": "Bass", "threshold": 1.3, "hysteresis": 0.3,
                "min_interval": 0.05, "hold": 0.1, "floor": 0.02}}"#,
        )
        .unwrap();
        assert!(matches!(
            old,
            ModulationSource::AudioTrigger { source: None, .. }
        ));
        let stem = ModulationSource::AudioStem {
            stem: Stem::Hats,
            gain: 2.0,
            smoothing: 0.5,
            attack: 0.0,
            enabled: true,
        };
        let mut back: ModulationSource =
            serde_json::from_str(&serde_json::to_string(&stem).unwrap()).unwrap();
        assert!(matches!(
            back,
            ModulationSource::AudioStem {
                stem: Stem::Hats,
                gain: 2.0,
                smoothing: 0.5,
                attack: 0.0,
                enabled: true
            }
        ));
        let hats = values(AudioSourceValues {
            stems: [0.0, 0.0, 0.3, 0.0, 0.0, 0.0],
            ..Default::default()
        });
        let up = back.calculate(0.0, 0.01, 120.0, f32::NAN, &hats, 0.0);
        assert!((up - 0.6).abs() < 1e-6, "{up}");
        let down = back.calculate(0.0, 0.01, 120.0, f32::NAN, &values(Default::default()), up);
        assert!((down - 0.3).abs() < 1e-6, "{down}");
    }

    #[test]
    fn the_follower_rises_at_attack_and_falls_at_release() {
        assert_eq!(follow(0.0, 1.0, 0.0, 0.9), 1.0, "instant attack");
        assert!(
            (follow(1.0, 0.0, 0.0, 0.9) - 0.9).abs() < 1e-6,
            "slow release"
        );
        assert!((follow(0.0, 1.0, 0.5, 0.0) - 0.5).abs() < 1e-6);
    }
}
