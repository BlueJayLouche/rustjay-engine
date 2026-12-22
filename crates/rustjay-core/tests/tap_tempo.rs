//! Tap tempo and the audio beat grid: the tempo a user taps, or the beat
//! tracker is sure of, is the tempo and phase LFOs run at.

use rustjay_core::AudioState;
use rustjay_core::modulation::{AudioValues, LFOWaveform, ModulationEngine, ModulationSource};

/// A tempo-synced LFO with a four-beat cycle (division 4).
fn four_beat_lfo() -> ModulationSource {
    ModulationSource::LFO {
        waveform: LFOWaveform::Sine,
        frequency: 1.0,
        phase: 0.0,
        amplitude: 1.0,
        bipolar: true,
        tempo_sync: true,
        division: 4,
        phase_offset_degrees: 0.0,
        enabled: true,
        last_beat_phase: 0.0,
    }
}

fn phase(engine: &ModulationEngine) -> f32 {
    match engine.sources[0].source {
        ModulationSource::LFO { phase, .. } => phase,
        _ => unreachable!(),
    }
}

#[test]
fn lfos_run_at_the_tapped_tempo_from_the_next_frame() {
    let audio = AudioValues::default();
    for tapped in [200.0_f32, 50.0, 128.0] {
        let mut engine = ModulationEngine::new();
        engine.add_source(four_beat_lfo());
        for frame in 0..60 {
            engine.update(frame as f32 / 60.0, 120.0, 0.0, &audio);
        }
        let before = phase(&engine);
        // One second at the tapped tempo moves a four-beat LFO by bpm / 240.
        for frame in 60..120 {
            engine.update(frame as f32 / 60.0, tapped, 0.0, &audio);
        }
        let moved = (phase(&engine) - before).rem_euclid(1.0);
        let expected = (tapped / 240.0).rem_euclid(1.0);
        assert!(
            (moved - expected).abs() < 0.01,
            "tapped {tapped} BPM: the LFO moved {moved:.3} of a cycle in a second, not {expected:.3}"
        );
    }
}

#[test]
fn the_fourth_tap_sets_the_tempo_and_a_pause_starts_a_new_count() {
    let mut audio = AudioState::default();
    let start = audio.bpm;
    let beats: Vec<u32> = [10.0, 10.4, 10.8].map(|t| audio.tap(t)).to_vec();
    assert_eq!(beats, [0, 1, 2], "each tap is the next beat of the count");
    assert_eq!(audio.bpm, start, "three taps leave the tempo alone");
    assert_eq!(audio.tap_tempo_info, "Tap 1 more…");
    assert_eq!(audio.tap(11.2), 3);
    assert!((audio.bpm - 150.0).abs() < 0.01, "{}", audio.bpm);
    assert_eq!(audio.tap_tempo_info, "150.0 BPM (4 taps)");
    // Tapping on, the tempo follows the last eight taps.
    for beat in 4..12 {
        audio.tap(11.2 + 0.5 * f64::from(beat - 3));
    }
    assert!((audio.bpm - 120.0).abs() < 0.01, "{}", audio.bpm);
    // A pause starts a new count without touching the tempo.
    assert_eq!(audio.tap(20.0), 0);
    assert!((audio.bpm - 120.0).abs() < 0.01);
    assert_eq!(audio.last_tap_time, 20.0);
}

#[test]
fn every_tap_puts_lfos_on_its_beat() {
    let mut engine = ModulationEngine::new();
    engine.add_source(four_beat_lfo());
    let mut free = four_beat_lfo();
    if let ModulationSource::LFO { tempo_sync, .. } = &mut free {
        *tempo_sync = false;
    }
    engine.add_source(free);
    let phases = |engine: &ModulationEngine| {
        engine
            .sources
            .iter()
            .map(|entry| match entry.source {
                ModulationSource::LFO { phase, .. } => phase,
                _ => unreachable!(),
            })
            .collect::<Vec<_>>()
    };
    let set = |engine: &mut ModulationEngine, to: f32| {
        for entry in &mut engine.sources {
            if let ModulationSource::LFO { phase, .. } = &mut entry.source {
                *phase = to;
            }
        }
    };
    set(&mut engine, 0.9);
    engine.align_to_tap(0);
    assert_eq!(
        phases(&engine),
        [0.0, 0.0],
        "the first tap restarts every LFO"
    );
    set(&mut engine, 0.9);
    engine.align_to_tap(3);
    assert_eq!(
        phases(&engine),
        [0.75, 0.9],
        "a four-beat LFO lands on beat 4; a free-running one is left alone"
    );
    engine.align_to_tap(5);
    assert_eq!(phases(&engine)[0], 0.25);
}

#[test]
fn a_confident_audio_grid_reaches_the_lfo_snap_and_an_unsure_one_doesnt() {
    let mut state = rustjay_core::EngineState::new();
    state.sync_source = rustjay_core::SyncSource::Audio;
    state.audio.beat_phase = 0.4;
    state.audio.tempo_confidence = rustjay_core::STABLE_CONFIDENCE;
    assert_eq!(state.stable_beat_phase(), 0.4);
    // Unsure: a ramp that never wraps, so a wandering grid can't jerk the LFOs.
    state.audio.tempo_confidence = rustjay_core::STABLE_CONFIDENCE - 0.01;
    assert_eq!(state.stable_beat_phase(), 0.0);
}
