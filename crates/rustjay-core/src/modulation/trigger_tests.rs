//! The audio trigger: firing and its envelope, saving it, and its floor.
use super::*;
use crate::routing::FftBand;

fn trigger(hold: f32) -> ModulationSource {
    ModulationSource::AudioTrigger {
        band: FftBand::Bass,
        threshold: 1.3,
        hysteresis: 0.3,
        min_interval: 0.05,
        hold,
        floor: 0.0,
        source: None,
        armed: true,
        since_fire: 10.0,
        hold_left: 0.0,
        average: 0.0,
        count_seen: None,
        phase_seen: None,
    }
}

/// `energy_in_range` reads the spectrum, so a loud low band means a loud
/// first bin.
fn audio(level: f32) -> (Vec<f32>, f32) {
    (vec![level; 64], level)
}

fn tick(src: &mut ModulationSource, level: f32, dt: f32) -> f32 {
    let (spectrum, level) = audio(level);
    let vals = AudioSourceValues {
        fft: &spectrum,
        level,
        sample_rate: 44100.0,
        ..Default::default()
    };
    let mut sources = HashMap::new();
    sources.insert(0u32, vals);
    let audio = AudioValues::from(sources);
    src.calculate(0.0, dt, 120.0, 0.0, &audio, 0.0)
}

/// A band hit that re-arms within the hold presses anew: the gate closes
/// for a frame, so a pad or a gated envelope sees each hit.
#[test]
fn a_hit_within_the_hold_presses_anew() {
    let mut t = trigger(0.2);
    for _ in 0..50 {
        tick(&mut t, 0.05, 0.02);
    }
    let (mut prev, mut presses) = (0.0, 0);
    for _ in 0..10 {
        // A hit, then quiet enough to re-arm: 0.06 s a cycle, inside the hold.
        for level in [1.0, 0.01, 0.01] {
            let out = tick(&mut t, level, 0.02);
            if out > 0.5 && prev <= 0.5 {
                presses += 1;
            }
            prev = out;
        }
    }
    assert_eq!(presses, 10, "a press a hit");
}

/// The order it was found in (vp404): a band trigger assigned to a pad
/// first, then its **Fires on** switched to the Snare's onsets, as the
/// Modulation tab switches it (what the last source saw resets, the gate's
/// state stays). Through the engine to the pad's value, each snare is a new
/// press: the one press used to hold for ever.
#[test]
fn switched_to_onsets_after_assigning_each_snare_presses_the_pad() {
    let mut engine = ModulationEngine::new();
    let uuid = engine.add_source(trigger(0.1));
    engine.assign("pad0_trig", &uuid, 1.0, None);
    let frame = |e: &mut ModulationEngine, t: f32, level: f32, snare: u32| {
        let (spectrum, level) = audio(level);
        let vals = AudioSourceValues {
            fft: &spectrum,
            level,
            sample_rate: 44100.0,
            onsets: [0, snare, 0, 0, 0, 0],
            ..Default::default()
        };
        e.update(
            t,
            120.0,
            0.0,
            &AudioValues::from(HashMap::from([(0u32, vals)])),
        );
        e.get_modulation("pad0_trig")
    };
    let mut t = 0.0;
    // Band hits open its gate.
    for k in 0..60 {
        t += 0.016;
        frame(&mut engine, t, if k % 20 == 19 { 1.0 } else { 0.05 }, 0);
    }
    let i = engine.source_idx(&uuid).unwrap();
    if let ModulationSource::AudioTrigger {
        source,
        count_seen,
        phase_seen,
        ..
    } = &mut engine.sources[i].source
    {
        (*source, *count_seen, *phase_seen) = (Some(TriggerSource::Onset(Stem::Snare)), None, None);
    }
    // A busy snare: an onset every 6 frames, about the bands' refractory.
    let (mut snare, mut prev, mut presses) = (0, 0.0, 0);
    for k in 0..600 {
        t += 0.016;
        if k % 6 == 0 {
            snare += 1;
        }
        let pad = frame(&mut engine, t, 0.05, snare);
        if pad > 0.5 && prev <= 0.5 {
            presses += 1;
        }
        prev = pad;
    }
    assert_eq!(
        presses,
        snare - 1,
        "a press a snare (the first is first sight)"
    );
}

#[test]
fn a_jump_in_energy_opens_the_gate_for_the_hold() {
    let mut t = trigger(0.2);
    // Settle the running average low.
    for _ in 0..50 {
        tick(&mut t, 0.05, 0.016);
    }
    assert_eq!(tick(&mut t, 1.0, 0.016), 1.0, "a hit fires");
    // Gate stays open across the hold, then closes.
    assert_eq!(tick(&mut t, 0.05, 0.1), 1.0, "still held");
    assert_eq!(tick(&mut t, 0.05, 0.2), 0.0, "released after the hold");
}

/// Without hysteresis a single hit refires all the way down its own decay.
#[test]
fn it_does_not_refire_before_re_arming() {
    let mut t = trigger(0.01);
    for _ in 0..50 {
        tick(&mut t, 0.05, 0.016);
    }
    assert_eq!(tick(&mut t, 1.0, 0.016), 1.0);
    // Energy still high: no second fire, and the hold has expired.
    let mut fired_again = false;
    for _ in 0..10 {
        if tick(&mut t, 1.0, 0.05) == 1.0 {
            fired_again = true;
        }
    }
    assert!(
        !fired_again,
        "stayed disarmed while the band was still loud"
    );
}

#[test]
fn a_gated_adsr_follows_its_trigger() {
    // And with any mod-on-mod present, which evaluates every source on a
    // copy: the trigger's state has to survive it (#372).
    for mod_on_mod in [false, true] {
        a_gated_adsr_follows_its_trigger_with(mod_on_mod);
    }
}

fn a_gated_adsr_follows_its_trigger_with(mod_on_mod: bool) {
    let mut engine = ModulationEngine::new();
    if mod_on_mod {
        let a = engine.add_source(ModulationSource::sine_lfo(1.0));
        let b = engine.add_source(ModulationSource::sine_lfo(0.5));
        engine.assign_mod_on_mod(&a, "frequency", &b, 0.5);
    }
    let trig = engine.add_source(trigger(0.2));
    let adsr = engine.add_source(ModulationSource::ADSR {
        gate_source: Some(trig.clone()),
        attack: 0.01,
        decay: 0.01,
        sustain: 1.0,
        release: 0.01,
        stage: ADSRStage::Idle,
        stage_time: 0.0,
        gate: false,
        current_level: 0.0,
    });
    engine.assign("spin", &adsr, 1.0, None);

    let quiet = |e: &mut ModulationEngine, t: f32| {
        let vals = AudioSourceValues {
            fft: &[0.05; 64],
            level: 0.05,
            sample_rate: 44100.0,
            ..Default::default()
        };
        let mut sources = HashMap::new();
        sources.insert(0u32, vals);
        e.update(t, 120.0, 0.0, &AudioValues::from(sources));
    };
    let loud = |e: &mut ModulationEngine, t: f32| {
        let vals = AudioSourceValues {
            fft: &[1.0; 64],
            level: 1.0,
            sample_rate: 44100.0,
            ..Default::default()
        };
        let mut sources = HashMap::new();
        sources.insert(0u32, vals);
        e.update(t, 120.0, 0.0, &AudioValues::from(sources));
    };

    let mut t = 0.0;
    for _ in 0..60 {
        t += 0.016;
        quiet(&mut engine, t);
    }
    assert_eq!(
        engine.get_modulation("spin"),
        0.0,
        "silent before the hit (mod-on-mod {mod_on_mod})"
    );

    t += 0.016;
    loud(&mut engine, t);
    // One more frame: the gate is applied from the trigger's value.
    t += 0.016;
    quiet(&mut engine, t);
    for _ in 0..3 {
        t += 0.016;
        quiet(&mut engine, t);
    }
    assert!(
        engine.get_modulation("spin") > 0.0,
        "the hit opened the envelope (mod-on-mod {mod_on_mod})"
    );
    // The offset LFO's own frequency is still its base: the offset is
    // applied to a copy each frame, never stored.
    if let ModulationSource::LFO { frequency, .. } = engine.sources[0].source {
        assert_eq!(frequency, 1.0, "the mod-on-mod offset stuck");
    }
}

#[cfg(test)]
mod trigger_serde_tests {
    use super::*;
    use crate::routing::FftBand;

    /// A scene carrying a trigger and a gated envelope has to come back with
    /// both, and with the gate still pointing at the trigger.
    #[test]
    fn a_trigger_and_its_envelope_round_trip() {
        let mut engine = ModulationEngine::new();
        let trig = engine.add_source(ModulationSource::AudioTrigger {
            band: FftBand::Bass,
            threshold: 1.4,
            hysteresis: 0.25,
            min_interval: 0.06,
            hold: 0.15,
            floor: 0.02,
            source: None,
            armed: true,
            since_fire: 0.0,
            hold_left: 0.0,
            average: 0.0,
            count_seen: None,
            phase_seen: None,
        });
        engine.add_source(ModulationSource::ADSR {
            gate_source: Some(trig.clone()),
            attack: 0.05,
            decay: 0.1,
            sustain: 0.6,
            release: 0.2,
            stage: ADSRStage::Idle,
            stage_time: 0.0,
            gate: false,
            current_level: 0.0,
        });

        let json = serde_json::to_string(&engine).expect("serialise");
        let back: ModulationEngine = serde_json::from_str(&json).expect("deserialise");

        let kinds: Vec<&str> = back
            .sources
            .iter()
            .map(|e| match e.source {
                ModulationSource::AudioTrigger { .. } => "trigger",
                ModulationSource::ADSR { .. } => "adsr",
                _ => "other",
            })
            .collect();
        assert!(kinds.contains(&"trigger"), "{kinds:?}");

        let gate = back.sources.iter().find_map(|e| match &e.source {
            ModulationSource::ADSR { gate_source, .. } => gate_source.clone(),
            _ => None,
        });
        assert_eq!(gate.as_deref(), Some(trig.as_str()), "the gate survived");

        // Band and hold are settings, not runtime state, so they must persist.
        let held = back.sources.iter().find_map(|e| match &e.source {
            ModulationSource::AudioTrigger { hold, band, .. } => Some((*hold, *band)),
            _ => None,
        });
        assert_eq!(held, Some((0.15, FftBand::Bass)));
    }
}

#[cfg(test)]
mod trigger_floor_tests {
    use super::*;
    use crate::routing::FftBand;

    fn tick(src: &mut ModulationSource, level: f32, dt: f32) -> f32 {
        let spectrum = vec![level; 64];
        let vals = AudioSourceValues {
            fft: &spectrum,
            level,
            sample_rate: 44100.0,
            ..Default::default()
        };
        let mut sources = HashMap::new();
        sources.insert(0u32, vals);
        src.calculate(0.0, dt, 120.0, 0.0, &AudioValues::from(sources), 0.0)
    }

    fn trigger(floor: f32) -> ModulationSource {
        ModulationSource::AudioTrigger {
            band: FftBand::Bass,
            threshold: 1.3,
            hysteresis: 0.3,
            min_interval: 0.0,
            hold: 0.05,
            floor,
            source: None,
            armed: true,
            since_fire: 10.0,
            hold_left: 0.0,
            average: 0.0,
            count_seen: None,
            phase_seen: None,
        }
    }

    /// `threshold` is a ratio of a rolling average, so in a quiet band it scales
    /// down with the material and a modest rise clears it. The floor is the
    /// absolute level that says "that was not a hit".
    ///
    /// Levels here are what `energy_in_range` reports — dB-normalised into
    /// 0..1, the same scale the frequency monitor draws — so an amplitude of
    /// 0.05 reads as roughly 0.57, not 0.05.
    #[test]
    fn the_floor_holds_back_a_quiet_band() {
        let mut with_floor = trigger(0.7);
        let mut without = trigger(0.0);
        for _ in 0..120 {
            tick(&mut with_floor, 0.01, 0.016);
            tick(&mut without, 0.01, 0.016);
        }
        // Beats the rolling average several times over, but is not loud.
        assert_eq!(
            tick(&mut without, 0.05, 0.016),
            1.0,
            "without a floor, a quiet rise fires"
        );
        assert_eq!(
            tick(&mut with_floor, 0.05, 0.016),
            0.0,
            "with a floor, the same rise does not"
        );
    }

    #[test]
    fn a_loud_hit_still_clears_the_floor() {
        let mut t = trigger(0.7);
        for _ in 0..120 {
            tick(&mut t, 0.01, 0.016);
        }
        assert_eq!(tick(&mut t, 0.9, 0.016), 1.0, "a real hit fires");
    }
}

#[cfg(test)]
mod manual_gate_tests {
    use super::*;
    use crate::routing::FftBand;

    fn quiet_update(engine: &mut ModulationEngine, t: f32) {
        let vals = AudioSourceValues {
            fft: &[0.0005; 64],
            level: 0.0005,
            sample_rate: 44100.0,
            ..Default::default()
        };
        let mut sources = HashMap::new();
        sources.insert(0u32, vals);
        engine.update(t, 120.0, 0.0, &AudioValues::from(sources));
    }

    fn adsr(gate_source: Option<String>) -> ModulationSource {
        ModulationSource::ADSR {
            gate_source,
            attack: 0.05,
            decay: 0.1,
            sustain: 0.8,
            release: 0.2,
            stage: ADSRStage::Idle,
            stage_time: 0.0,
            gate: false,
            current_level: 0.0,
        }
    }

    /// Firing by hand works while nothing else drives the envelope.
    #[test]
    fn the_manual_gate_works_without_a_trigger() {
        let mut engine = ModulationEngine::new();
        let a = engine.add_source(adsr(None));
        engine.assign("spin", &a, 1.0, None);
        engine.trigger_adsr(&a);
        let mut t = 0.0;
        for _ in 0..5 {
            t += 0.016;
            quiet_update(&mut engine, t);
        }
        assert!(engine.get_modulation("spin") > 0.0, "the envelope opened");
    }

    /// With a trigger attached, the gate is re-applied from that trigger every
    /// frame — so pressing the button by hand is undone immediately.
    #[test]
    fn the_manual_gate_is_overridden_by_a_trigger_source() {
        let mut engine = ModulationEngine::new();
        let trig = engine.add_source(ModulationSource::AudioTrigger {
            band: FftBand::Bass,
            threshold: 1.3,
            hysteresis: 0.3,
            min_interval: 0.05,
            hold: 0.1,
            floor: 0.9,
            source: None,
            armed: true,
            since_fire: 10.0,
            hold_left: 0.0,
            average: 0.0,
            count_seen: None,
            phase_seen: None,
        });
        let a = engine.add_source(adsr(Some(trig)));
        engine.assign("spin", &a, 1.0, None);
        engine.trigger_adsr(&a);
        let mut t = 0.0;
        for _ in 0..5 {
            t += 0.016;
            quiet_update(&mut engine, t);
        }
        assert_eq!(
            engine.get_modulation("spin"),
            0.0,
            "the trigger closed the gate the button opened"
        );
    }
}
