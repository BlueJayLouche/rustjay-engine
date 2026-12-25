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
fn an_lfo_doesnt_snap_when_the_audio_grid_wavers_mid_beat() {
    let mut state = rustjay_core::EngineState::new();
    state.sync_source = rustjay_core::SyncSource::Audio;
    let mut engine = ModulationEngine::new();
    let mut lfo = four_beat_lfo();
    if let ModulationSource::LFO { division, .. } = &mut lfo {
        *division = 2; // one beat: the divisions that snap
    }
    engine.add_source(lfo);
    let audio = AudioValues::default();
    let mut tick = |t: f32, confidence: f32, beat_phase: f32| {
        state.audio.tempo_confidence = confidence;
        state.audio.beat_phase = beat_phase;
        engine.update(t, 120.0, state.stable_beat_phase(), &audio);
        phase(&engine)
    };
    let sure = rustjay_core::STABLE_CONFIDENCE;
    tick(0.0, sure, 0.6);
    let before = tick(0.016, sure, 0.63);
    // Mid-beat the confidence dips under the line for a frame: no beat
    // passed, so the LFO runs on, rather than resetting as if one had.
    tick(0.032, sure - 0.01, 0.66);
    let after = tick(0.048, sure, 0.69);
    let moved = (after - before).rem_euclid(1.0);
    assert!(
        (moved - 2.0 * 0.016 * 2.0).abs() < 0.01,
        "the LFO moved {moved:.3} over two frames at 2 Hz"
    );
}

#[test]
fn a_confident_audio_grid_reaches_the_lfo_snap_and_an_unsure_one_doesnt() {
    let mut state = rustjay_core::EngineState::new();
    state.sync_source = rustjay_core::SyncSource::Audio;
    state.audio.beat_phase = 0.4;
    state.audio.tempo_confidence = rustjay_core::STABLE_CONFIDENCE;
    assert_eq!(state.stable_beat_phase(), 0.4);
    state.audio.downbeats = 7;
    assert_eq!(state.stable_downbeats(), Some(7));
    // Unsure: no clock at all, so a wandering grid can't jerk the LFOs.
    state.audio.tempo_confidence = rustjay_core::STABLE_CONFIDENCE - 0.01;
    assert!(state.stable_beat_phase().is_nan());
    assert_eq!(state.stable_downbeats(), None);
    assert_eq!(state.stable_beat(), None);
    // Another clock: its beats aren't the audio tracker's bars.
    state.audio.tempo_confidence = rustjay_core::STABLE_CONFIDENCE;
    state.audio.beats = 12;
    let beat = state.stable_beat().expect("a steady clock");
    assert_eq!(
        (beat.clock, beat.phase, beat.count),
        (rustjay_core::SyncSource::Audio, 0.4, Some(12)),
        "the tracker's phase and its beat count"
    );
    state.sync_source = rustjay_core::SyncSource::AbletonLink;
    assert_eq!(state.stable_downbeats(), None);
    // Link's phase runs through its quantum (a bar of 4): 0.3 of the bar is
    // 0.2 of its second beat.
    state.link.bpm = 120.0;
    state.link.quantum = 4.0;
    state.link.beat_phase = 0.3;
    assert_eq!(state.stable_beat_phase(), 0.3);
    let beat = state.stable_beat().expect("Link's clock");
    assert!((beat.phase - 0.2).abs() < 1e-6);
    assert_eq!(
        (beat.clock, beat.count),
        (rustjay_core::SyncSource::AbletonLink, None)
    );
}

/// MIDI, OSC and the web remote press the tracker's buttons through their
/// paths: on a rise past 0.5, once until released, Lock toggling the hand lock.
#[test]
fn a_tracker_button_presses_on_its_rising_edge() {
    use rustjay_core::AudioCommand;
    let mut state = rustjay_core::EngineState::new();
    assert!(
        !state.press_tracker_button("color/brightness", 1.0),
        "not a button"
    );

    assert!(state.press_tracker_button("audio/tempo_double", 1.0));
    assert_eq!(state.audio_command, AudioCommand::DoubleTempo);
    state.audio_command = AudioCommand::None;
    state.press_tracker_button("audio/tempo_double", 0.8);
    assert_eq!(
        state.audio_command,
        AudioCommand::None,
        "held: no second press"
    );
    state.press_tracker_button("audio/tempo_double", 0.2);
    state.press_tracker_button("audio/tempo_double", 0.6);
    assert_eq!(
        state.audio_command,
        AudioCommand::DoubleTempo,
        "released, pressed"
    );

    state.press_tracker_button("audio/tempo_lock", 1.0);
    assert_eq!(state.audio_command, AudioCommand::Lock(true));
    state.audio.tempo_hand_locked = true;
    state.press_tracker_button("audio/tempo_lock", 0.0);
    state.press_tracker_button("audio/tempo_lock", 1.0);
    assert_eq!(
        state.audio_command,
        AudioCommand::Lock(false),
        "toggles the hand lock"
    );

    let taps = state.audio.tap_times.len();
    state.press_tracker_button("audio/tap", 1.0);
    assert_eq!(state.audio.tap_times.len(), taps + 1);
    for (path, _) in rustjay_core::TRACKER_BUTTONS {
        assert!(state.press_tracker_button(path, 0.0), "{path}");
    }
}
