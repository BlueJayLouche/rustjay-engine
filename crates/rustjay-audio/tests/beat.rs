//! The beat tracker on synthesised dance patterns with known beat times:
//! tempo, beat timing, volume independence, a tempo change, a breakdown the
//! grid rides through, the 16-bar flywheel, silence, the downbeat and the
//! hand overrides.

use rustjay_audio::analysis::{Activation, Analysis, Command, FPS, Grid, SOURCES, Source};

const SR: f32 = 48_000.0;

#[derive(Clone, Copy)]
struct Parts {
    kick: bool,
    hats: bool,
    /// A clap every this many beats, on the last of them (2: on 2 and 4).
    clap: u32,
    /// A bassline on random 16ths, never on the beat: the kick band is busy
    /// and off the beat.
    bassline: bool,
    /// A long bass note on every 1, so the bar has an accent.
    bass_on_one: bool,
    /// Stationary noise: loud, but no onsets.
    pad: bool,
}

const FULL: Parts = Parts {
    kick: true,
    hats: true,
    clap: 2,
    bassline: false,
    bass_on_one: false,
    pad: false,
};
const HATS_ONLY: Parts = Parts {
    kick: false,
    hats: true,
    clap: 0,
    bassline: false,
    bass_on_one: false,
    pad: false,
};
/// No kick: the claps carry the beat, over a syncopated bassline.
const NO_KICK: Parts = Parts {
    kick: false,
    hats: false,
    clap: 1,
    bassline: true,
    bass_on_one: false,
    pad: false,
};
const KICK_ONLY: Parts = Parts {
    hats: false,
    clap: 0,
    ..FULL
};
const KICK_HATS: Parts = Parts { clap: 0, ..FULL };
const PAD: Parts = Parts {
    kick: false,
    hats: false,
    clap: 0,
    bassline: false,
    bass_on_one: false,
    pad: true,
};
const SILENCE: Parts = Parts {
    kick: false,
    hats: false,
    clap: 0,
    bassline: false,
    bass_on_one: false,
    pad: false,
};

struct Song {
    samples: Vec<f32>,
    /// Every kick, in seconds.
    kicks: Vec<f32>,
    /// Section start times, in seconds.
    starts: Vec<f32>,
}

fn noise(seed: &mut u32) -> f32 {
    *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    (*seed >> 8) as f32 / (1 << 23) as f32 - 1.0
}

fn kick(out: &mut [f32], at: usize) {
    let mut ph = 0.0f32;
    for i in 0..(0.15 * SR) as usize {
        let tt = i as f32 / SR;
        ph += std::f32::consts::TAU * (45.0 + 75.0 * (-tt / 0.03).exp()) / SR;
        out[at + i] += 0.8 * ph.sin() * (-tt / 0.08).exp();
    }
}

fn clap(out: &mut [f32], at: usize, seed: &mut u32) {
    for i in 0..(0.06 * SR) as usize {
        out[at + i] += 0.3 * noise(seed) * (-(i as f32 / SR) / 0.02).exp();
    }
}

/// High-passed by a first difference.
fn hat(out: &mut [f32], at: usize, seed: &mut u32) {
    let mut last = 0.0;
    for i in 0..(0.03 * SR) as usize {
        let n = noise(seed);
        out[at + i] += 0.3 * (n - last) * (-(i as f32 / SR) / 0.01).exp();
        last = n;
    }
}

/// A step-sequenced groove: one string per drum, one character per step
/// (`per_beat` to a beat: 4 for 16ths, 3 for triplets), `x` a hit. Returns
/// the samples and every beat, in seconds.
fn groove(
    bpm: f32,
    seconds: f32,
    per_beat: usize,
    kicks: &str,
    claps: &str,
    hats: &str,
) -> (Vec<f32>, Vec<f32>) {
    let step = 60.0 / bpm / per_beat as f32;
    let steps = (seconds / step) as usize;
    let mut out = vec![0.0f32; ((seconds + 1.0) * SR) as usize];
    let mut seed = 1u32;
    for i in 0..steps {
        let at = (i as f32 * step * SR) as usize;
        let hit = |p: &str| p.as_bytes()[i % p.len()] == b'x';
        if hit(kicks) {
            kick(&mut out, at);
        }
        if hit(claps) {
            clap(&mut out, at, &mut seed);
        }
        if hit(hats) {
            hat(&mut out, at, &mut seed);
        }
    }
    out.truncate((steps as f32 * step * SR) as usize);
    out.iter_mut().for_each(|s| *s *= 0.5);
    let beats = (0..steps / per_beat)
        .map(|k| (k * per_beat) as f32 * step)
        .collect();
    (out, beats)
}

/// Grid beats in `from..to` the LFOs would snap to (confidence at the snap
/// line), and how many of them are 40 ms or more from any true beat.
fn confident_off(r: &Run, truth: &[f32], from: f32, to: f32) -> (usize, usize) {
    let sure: Vec<f32> = r
        .beats
        .iter()
        .copied()
        .filter(|b| (from..to).contains(b))
        .filter(|b| grid_at(r, *b).confidence >= rustjay_core::STABLE_CONFIDENCE)
        .collect();
    let off = sure
        .iter()
        .filter(|b| !truth.iter().any(|t| (t - *b).abs() < 0.04))
        .count();
    (off, sure.len())
}

fn song(sections: &[(f32, u32, Parts)], gain: f32) -> Song {
    let total: f32 = sections
        .iter()
        .map(|(bpm, bars, _)| *bars as f32 * 4.0 * 60.0 / bpm)
        .sum();
    let mut out = vec![0.0f32; ((total + 1.0) * SR) as usize];
    let (mut kicks, mut starts, mut t0, mut seed) = (Vec::new(), Vec::new(), 0.0f32, 1u32);
    for &(bpm, bars, parts) in sections {
        starts.push(t0);
        let beat = 60.0 / bpm;
        let len = bars as f32 * 4.0 * beat;
        if parts.pad {
            for s in &mut out[(t0 * SR) as usize..((t0 + len) * SR) as usize] {
                *s += 0.1 * noise(&mut seed);
            }
        }
        for k in 0..bars * 4 {
            let t = t0 + k as f32 * beat;
            let at = (t * SR) as usize;
            if parts.kick {
                kicks.push(t);
                kick(&mut out, at);
            }
            if parts.bass_on_one && k % 4 == 0 {
                for i in 0..(0.3 * SR) as usize {
                    let tt = i as f32 / SR;
                    out[at + i] +=
                        0.6 * (std::f32::consts::TAU * 55.0 * tt).sin() * (-tt / 0.2).exp();
                }
            }
            if parts.bassline {
                for j in 1..4 {
                    if noise(&mut seed) < -0.3 {
                        continue;
                    }
                    let at = ((t + j as f32 * beat / 4.0) * SR) as usize;
                    let hz = [55.0, 65.4, 73.4, 82.4][(noise(&mut seed).abs() * 3.99) as usize];
                    for i in 0..(0.12 * SR) as usize {
                        let tt = i as f32 / SR;
                        out[at + i] +=
                            0.6 * (std::f32::consts::TAU * hz * tt).sin() * (-tt / 0.08).exp();
                    }
                }
            }
            if parts.clap > 0 && k % parts.clap == parts.clap - 1 {
                clap(&mut out, at, &mut seed);
            }
            if parts.hats {
                // Offbeats.
                hat(&mut out, ((t + beat / 2.0) * SR) as usize, &mut seed);
            }
        }
        t0 += len;
    }
    // The spare second only caught the last hits' tails; silence would stop the grid.
    out.truncate((total * SR) as usize);
    out.iter_mut().for_each(|s| *s *= gain);
    Song {
        samples: out,
        kicks,
        starts,
    }
}

/// The grid at every frame, and when each beat fired (seconds).
struct Run {
    grids: Vec<Grid>,
    beats: Vec<f32>,
    downbeats: Vec<f32>,
    analysis: Analysis,
}

fn run(samples: &[f32]) -> Run {
    // `RUSTJAY_AUDIO_ML=1 cargo test --test beat`: these tests on the learned
    // activation, which isn't the default (AUDIO_ML M2: not until it wins).
    let ml = std::env::var_os("RUSTJAY_AUDIO_ML").is_some();
    run_on(
        samples,
        if ml {
            Activation::Model
        } else {
            Activation::Flux
        },
    )
}

fn run_on(samples: &[f32], activation: Activation) -> Run {
    let mut r = Run {
        grids: Vec::new(),
        beats: Vec::new(),
        downbeats: Vec::new(),
        analysis: Analysis::new(SR),
    };
    // On the model, its onsets too, as the suite was written before they split.
    r.analysis.set_activation(activation);
    r.analysis.set_onset_model(activation == Activation::Model);
    feed(&mut r, samples);
    r
}

/// Feed in 10 ms blocks, as an audio callback would.
fn feed(r: &mut Run, samples: &[f32]) {
    for block in samples.chunks(480) {
        r.analysis.push(block);
        let s = *r.analysis.snapshot();
        let last = r.grids.last().copied().unwrap_or_default();
        let t = s.frame as f32 / FPS;
        if s.grid.beats != last.beats {
            r.beats.push(t);
        }
        if s.grid.downbeats != last.downbeats {
            r.downbeats.push(t);
        }
        r.grids.push(s.grid);
    }
}

fn grid_at(r: &Run, t: f32) -> Grid {
    r.grids[((t * FPS) as usize).min(r.grids.len() - 1)]
}

/// Signed error of each beat in `from..to` to its nearest kick, sorted.
fn errors(r: &Run, kicks: &[f32], from: f32, to: f32) -> Vec<f32> {
    let mut e: Vec<f32> = r
        .beats
        .iter()
        .filter(|b| (from..to).contains(*b))
        .map(|b| {
            let k = kicks
                .iter()
                .min_by(|x, y| (*x - b).abs().total_cmp(&(*y - b).abs()))
                .unwrap();
            b - k
        })
        .collect();
    e.sort_by(f32::total_cmp);
    e
}

fn median(v: &[f32]) -> f32 {
    v[v.len() / 2]
}

#[test]
fn steady_tempo_and_beats_on_the_kick() {
    let s = song(&[(128.0, 24, FULL)], 0.5);
    let r = run(&s.samples);
    let g = grid_at(&r, 40.0);
    assert!((g.bpm - 128.0).abs() < 1.0, "bpm {}", g.bpm);
    assert!(g.locked && g.confidence > 0.5, "{g:?}");
    let e = errors(&r, &s.kicks, 10.0, 44.0);
    let abs: Vec<f32> = {
        let mut a: Vec<f32> = e.iter().map(|x| x.abs()).collect();
        a.sort_by(f32::total_cmp);
        a
    };
    assert!(e.len() > 65, "{} beats", e.len());
    assert!(
        median(&abs) < 0.025,
        "median beat error {:.1} ms",
        median(&e) * 1e3
    );
    assert!(
        abs[abs.len() * 95 / 100] < 0.05,
        "p95 beat error {:.1} ms",
        abs[abs.len() * 95 / 100] * 1e3
    );
}

#[test]
fn a_steady_beat_stays_sure_enough_to_snap_lfos() {
    // Claps on 2 and 4 repeat every two beats: periodic, not doubt.
    for bpm in [124.0, 126.0, 128.0] {
        let r = run(&song(&[(bpm, 32, FULL)], 0.5).samples);
        let least = r.grids[(20.0 * FPS) as usize..]
            .iter()
            .map(|g| g.confidence)
            .fold(1.0, f32::min);
        assert!(
            least >= rustjay_core::STABLE_CONFIDENCE,
            "{bpm} BPM: confidence fell to {least:.2}"
        );
    }
}

#[test]
fn fast_four_on_the_floor_keeps_its_tempo() {
    // Kicks and off-beat hats make one eighth-note pulse in the mix, where a
    // beat and a half lines up as well as a beat; the kick tells them apart.
    for bpm in [150.0, 155.0, 160.0] {
        let s = song(&[(bpm, 32, FULL)], 0.5);
        let r = run(&s.samples);
        let g = grid_at(&r, 40.0);
        assert!((g.bpm - bpm).abs() < 1.0, "{bpm} BPM found as {}", g.bpm);
        let mut abs: Vec<f32> = errors(&r, &s.kicks, 20.0, 45.0)
            .iter()
            .map(|x| x.abs())
            .collect();
        abs.sort_by(f32::total_cmp);
        assert!(
            median(&abs) < 0.025,
            "{bpm} BPM: median beat error {:.1} ms",
            median(&abs) * 1e3
        );
    }
}

/// Four-on-the-floor at the kick rate, sure of it, the grid's beats on the
/// beats and not half of them, over a minute at each tempo; and no pattern
/// sure of a grid off the beat, but for the known ones.
#[test]
fn every_tempo_from_60_to_200_on_every_pattern() {
    let mut cases = Vec::new();
    for i in 0..=56 {
        let bpm = 60.0 + 2.5 * i as f32;
        cases.push(("full", FULL, bpm, true));
        cases.push(("kick + hats", KICK_HATS, bpm, true));
        // Below 90 a lone kick leaves half a second of digital silence,
        // which stops the grid by design.
        if bpm >= 90.0 {
            cases.push(("kick only", KICK_ONLY, bpm, true));
        }
        if bpm >= 105.0 {
            cases.push(("no kick", NO_KICK, bpm, false));
        }
    }
    // A ratchet: these fail today (#344: the busy bassline repeats as well
    // at a wrong level as the claps at the beat), nothing else may, and one
    // that passes comes off the list.
    const KNOWN: [f32; 13] = [
        120.0, 130.0, 137.5, 170.0, 175.0, 180.0, 182.5, 185.0, 190.0, 192.5, 195.0, 197.5, 200.0,
    ];
    let results: Vec<_> = std::thread::scope(|scope| {
        let runs: Vec<_> = cases
            .iter()
            .map(|&(name, parts, bpm, right)| {
                scope.spawn(move || sweep_case(name, parts, bpm, right))
            })
            .collect();
        runs.into_iter().map(|r| r.join().unwrap()).collect()
    });
    let wrong: Vec<String> = cases
        .iter()
        .zip(&results)
        .filter_map(|(&(name, _, bpm, _), failed)| {
            let known = name == "no kick" && KNOWN.contains(&bpm);
            match failed {
                Some(f) if !known => Some(f.clone()),
                None if known => Some(format!("{name} at {bpm} passes: take it off KNOWN")),
                _ => None,
            }
        })
        .collect();
    assert!(
        wrong.is_empty(),
        "{} of {} cases:\n{}",
        wrong.len(),
        cases.len(),
        wrong.join("\n")
    );
}

fn sweep_case(name: &str, parts: Parts, bpm: f32, must_be_right: bool) -> Option<String> {
    let bars = (60.0 * bpm / 240.0).ceil() as u32;
    let s = song(&[(bpm, bars, parts)], 0.5);
    let r = run(&s.samples);
    let truth: Vec<f32> = (0..bars * 4).map(|k| k as f32 * 60.0 / bpm).collect();
    let (from, to) = (30.0, truth.last().unwrap() - 0.5);
    let g = grid_at(&r, to);
    let beats: Vec<f32> = r
        .beats
        .iter()
        .copied()
        .filter(|b| (from..to).contains(b))
        .collect();
    let on = beats
        .iter()
        .filter(|b| truth.iter().any(|t| (t - *b).abs() < 0.04))
        .count();
    let due = truth.iter().filter(|t| (from..to).contains(*t)).count();
    let right = (g.bpm / bpm - 1.0).abs() < 0.015
        && on * 10 >= beats.len() * 9
        && on * 10 >= due * 9
        && g.confidence >= rustjay_core::STABLE_CONFIDENCE;
    let (off, sure) = confident_off(&r, &truth, from, to);
    let ok = off * 20 <= sure && (right || !must_be_right);
    (!ok).then(|| {
        format!(
            "{name} at {bpm}: {:.1} BPM, {on} of {} beats on a beat ({due} due), confidence {:.2}, {off} of {sure} sure beats off",
            g.bpm,
            beats.len(),
            g.confidence
        )
    })
}

/// Grooves where the kick doesn't mark every beat: never sure of a grid off
/// the beat, where LFOs would snap between the hits. A ratchet: the known
/// ones are sure and wrong today (#345). A gate that rejected them rejected
/// real house too (these synthetic drums are cleaner than any mix); M2's
/// learned activation is the fix.
#[test]
fn grooves_dont_snap_off_the_beat() {
    const KNOWN: [(&str, f32); 12] = [
        ("DnB two-step", 140.0),
        ("DnB two-step", 160.0),
        ("DnB two-step", 174.0),
        ("boom bap", 90.0),
        ("breakbeat", 130.0),
        ("breakbeat", 100.0),
        ("gallop", 140.0),
        ("12/8", 60.0),
        ("waltz", 90.0),
        ("waltz", 96.0),
        ("waltz", 150.0),
        ("waltz", 165.0),
    ];
    let h8 = "x.x.x.x.x.x.x.x.";
    let dnb = ("x.........x.....", "....x.......x...", h8);
    // 12/8: the kick on 1 and 3, the snare on 2 and 4, triplet hats.
    let twelve = ("x.....x.....", "...x.....x..", "xxxxxxxxxxxx");
    // 3/4: the kick on 1, claps on 2 and 3, off-beat hats.
    let waltz = ("x...........", "....x...x...", "..x...x...x.");
    let cases = [
        ("DnB two-step", 140.0, 4, dnb),
        ("DnB two-step", 160.0, 4, dnb),
        ("DnB two-step", 170.0, 4, dnb),
        ("DnB two-step", 174.0, 4, dnb),
        (
            "boom bap",
            90.0,
            4,
            ("x.....x...x.....", "....x.......x...", h8),
        ),
        (
            "breakbeat",
            130.0,
            4,
            ("x.x.......xx....", "....x..x.x..x..x", h8),
        ),
        (
            "breakbeat",
            100.0,
            4,
            ("x..x......x.....", "....x.......x..x", h8),
        ),
        (
            "gallop",
            140.0,
            4,
            ("x..xx..xx..xx..x", "....x.......x...", h8),
        ),
        (
            "half-time",
            140.0,
            4,
            ("x...............", "........x.......", h8),
        ),
        (
            "half-time",
            150.0,
            4,
            ("x...............", "........x.......", h8),
        ),
        ("12/8", 60.0, 3, twelve),
        ("12/8", 66.0, 3, twelve),
        ("12/8", 80.0, 3, twelve),
        ("waltz", 90.0, 4, waltz),
        ("waltz", 96.0, 4, waltz),
        ("waltz", 120.0, 4, waltz),
        ("waltz", 150.0, 4, waltz),
        ("waltz", 165.0, 4, waltz),
    ];
    let failures: Vec<String> = std::thread::scope(|scope| {
        let runs: Vec<_> = cases
            .iter()
            .map(|&(name, bpm, per_beat, (k, c, h))| {
                scope.spawn(move || {
                    let (samples, truth) = groove(bpm, 60.0, per_beat, k, c, h);
                    let r = run(&samples);
                    let (off, sure) = confident_off(&r, &truth, 20.0, 59.0);
                    let known = KNOWN.contains(&(name, bpm));
                    match (off * 20 > sure, known) {
                        (true, false) => Some(format!(
                            "{name} at {bpm}: {off} of {sure} sure beats off the beat ({:.1} BPM)",
                            grid_at(&r, 59.0).bpm
                        )),
                        (false, true) => Some(format!("{name} at {bpm} passes: take it off KNOWN")),
                        _ => None,
                    }
                })
            })
            .collect();
        runs.into_iter().filter_map(|r| r.join().unwrap()).collect()
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn after_a_pause_the_grid_starts_over() {
    // A hats-only intro after a pause.
    let s = song(
        &[
            (126.0, 16, FULL),
            (126.0, 16, SILENCE),
            (126.0, 16, HATS_ONLY),
            (126.0, 8, FULL),
        ],
        0.5,
    );
    let r = run(&s.samples);
    let truth: Vec<f32> = (0..56 * 4).map(|k| k as f32 * 60.0 / 126.0).collect();
    // Known: with nothing but off-beat hats there's no telling they're off
    // the beat, and the grid is sure of them. A ratchet: when this passes,
    // make it the check.
    let (off, sure) = confident_off(&r, &truth, s.starts[2], s.starts[3]);
    assert!(
        off * 20 > sure,
        "the hats intro passes now ({off} of {sure} sure beats off): assert it"
    );
    // A new track after a pause: its own tempo, never the last one's.
    let s = song(
        &[(126.0, 16, FULL), (126.0, 8, SILENCE), (140.0, 24, FULL)],
        0.5,
    );
    let r = run(&s.samples);
    for i in 0..60 {
        let t = s.starts[2] + 0.2 * i as f32;
        let bpm = grid_at(&r, t).bpm;
        assert!(
            bpm == 0.0 || (bpm - 140.0).abs() < 2.0,
            "{bpm} BPM {:.1} s into the new track",
            t - s.starts[2]
        );
    }
}

#[test]
fn the_same_at_minus_40_db() {
    let loud = run(&song(&[(128.0, 16, FULL)], 0.5).samples);
    let quiet = run(&song(&[(128.0, 16, FULL)], 0.005).samples);
    let (a, b) = (grid_at(&loud, 29.0), grid_at(&quiet, 29.0));
    assert!((a.bpm - b.bpm).abs() < 0.5, "{} vs {}", a.bpm, b.bpm);
    let near = |t: f32, v: &[f32]| v.iter().any(|x| (x - t).abs() < 0.02);
    let late: Vec<f32> = loud.beats.iter().copied().filter(|t| *t > 15.0).collect();
    let matched = late.iter().filter(|t| near(**t, &quiet.beats)).count();
    assert!(
        matched * 10 >= late.len() * 9,
        "{matched}/{} beats matched",
        late.len()
    );
    // A trigger on the kick fires the same at any volume.
    let kicks = |r: &Run| r.analysis.snapshot().sources[Source::Kick as usize].onsets;
    assert!(kicks(&loud) >= 60, "{} kick onsets loud", kicks(&loud));
    assert_eq!(kicks(&loud), kicks(&quiet), "kick onsets loud vs quiet");
}

#[test]
fn the_beat_comes_from_the_mix_when_the_kick_band_is_off_it() {
    let bpm = 112.0;
    let s = song(&[(bpm, 24, NO_KICK)], 0.5);
    let r = run(&s.samples);
    let g = grid_at(&r, 45.0);
    assert!((g.bpm - bpm).abs() < 1.0, "bpm {}", g.bpm);
    let claps: Vec<f32> = (0..24 * 4).map(|k| k as f32 * 60.0 / bpm).collect();
    let mut abs: Vec<f32> = errors(&r, &claps, 15.0, 50.0)
        .iter()
        .map(|x| x.abs())
        .collect();
    abs.sort_by(f32::total_cmp);
    assert!(abs.len() > 55, "{} beats", abs.len());
    assert!(
        median(&abs) < 0.025,
        "median beat error {:.1} ms",
        median(&abs) * 1e3
    );
}

#[test]
fn follows_a_tempo_change() {
    let s = song(&[(124.0, 16, FULL), (140.0, 24, FULL)], 0.5);
    let r = run(&s.samples);
    let before = grid_at(&r, s.starts[1] - 0.5);
    assert!((before.bpm - 124.0).abs() < 1.0, "before {}", before.bpm);
    let after = grid_at(&r, s.starts[1] + 20.0);
    assert!(
        (after.bpm - 140.0).abs() < 1.0,
        "20 s after the change {}",
        after.bpm
    );
}

#[test]
fn rides_a_breakdown_and_the_drop_lands_on_the_grid() {
    let s = song(
        &[(126.0, 16, FULL), (126.0, 8, HATS_ONLY), (126.0, 8, FULL)],
        0.5,
    );
    let r = run(&s.samples);
    let mid = grid_at(&r, s.starts[2] - 0.2);
    assert!((mid.bpm - 126.0).abs() < 1.0, "end of breakdown {mid:?}");
    // The first two bars after the drop, before the music could pull it back.
    let drop = s.starts[2];
    let e = errors(&r, &s.kicks, drop, drop + 4.0 * 60.0 / 126.0 * 2.0);
    assert!(
        !e.is_empty() && e.iter().all(|x| x.abs() < 0.04),
        "drop errors {e:?}"
    );
    // Sure enough for the LFO snap again within two bars of the kick coming
    // back (the ~5 s autocorrelation window is still half breakdown), not 16.
    let after = grid_at(&r, drop + 2.0 * 4.0 * 60.0 / 126.0).confidence;
    assert!(
        after >= rustjay_core::STABLE_CONFIDENCE,
        "confidence {after:.2} two bars after the drop"
    );
}

#[test]
fn stops_after_16_unsupported_bars() {
    // The pad's entry is itself a hit on a bar line, so count from inside it.
    let s = song(&[(126.0, 16, FULL), (126.0, 24, PAD)], 0.5);
    let r = run(&s.samples);
    let bar = 4.0 * 60.0 / 126.0;
    let at_12 = grid_at(&r, s.starts[1] + 12.0 * bar);
    assert!(at_12.bpm > 0.0, "stopped before 12 unsupported bars");
    let at_20 = grid_at(&r, s.starts[1] + 20.0 * bar);
    assert_eq!(
        at_20.bpm, 0.0,
        "still running after 20 unsupported bars: {at_20:?}"
    );
}

/// Room tone and hiss: white noise, or brown (low-heavy), at `db` dBFS RMS.
fn steady_noise(seconds: f32, brown: bool, db: f32, mut seed: u32) -> Vec<f32> {
    let mut acc = 0.0f32;
    let mut out: Vec<f32> = (0..(seconds * SR) as usize)
        .map(|_| {
            let w = noise(&mut seed);
            acc = acc * 0.995 + w;
            if brown { acc } else { w }
        })
        .collect();
    let rms = (out.iter().map(|x| x * x).sum::<f32>() / out.len() as f32).sqrt();
    let g = 10f32.powf(db / 20.0) / rms;
    out.iter_mut().for_each(|x| *x *= g);
    out
}

/// A sine at `hz`, `db` dBFS RMS, its phase kept in f64 so it stays clean.
fn tone(seconds: f32, hz: f64, db: f32) -> Vec<f32> {
    let a = 10f32.powf(db / 20.0) * std::f32::consts::SQRT_2;
    (0..(seconds * SR) as usize)
        .map(|i| a * (std::f64::consts::TAU * (i as f64 * hz / SR as f64).fract()).sin() as f32)
        .collect()
}

#[test]
fn steady_noise_starts_no_grid() {
    // Its beats would fire through a pause between tracks, at any confidence.
    // From the analyser's start, and after a set and a 6 s pause.
    let mut set = song(&[(126.0, 16, FULL)], 0.5).samples;
    set.extend(vec![0.0; (6.0 * SR) as usize]);
    let from = set.len() / 480;
    for seed in 1..=8 {
        for brown in [false, true] {
            for db in [-50.0, -40.0, -20.0] {
                let what = if brown { "brown" } else { "white" };
                let quiet = steady_noise(60.0, brown, db, seed);
                let r = run(&quiet);
                let ran = r.grids.iter().filter(|g| g.bpm > 0.0).count();
                assert_eq!(
                    ran, 0,
                    "{what} noise (seed {seed}) at {db} dBFS ran a grid for {ran} frames"
                );
                let r = run(&[set.as_slice(), &quiet].concat());
                let ran = r.grids[from..].iter().filter(|g| g.bpm > 0.0).count();
                assert_eq!(
                    ran, 0,
                    "after a set, {what} noise (seed {seed}) at {db} dBFS ran a grid for {ran} frames"
                );
            }
        }
    }
}

/// The learned activation, which isn't the default yet: it holds a steady
/// beat and counts its kicks, it reports bass notes (Flux reports none), and
/// steady noise starts no grid on it (its kick and snare fire on white noise;
/// the hits that start a grid are the DSP's).
#[test]
fn the_model_holds_a_steady_beat_and_noise_starts_no_grid() {
    let s = song(&[(128.0, 24, FULL)], 0.5);
    let r = run_on(&s.samples, Activation::Model);
    let g = grid_at(&r, 40.0);
    assert!((g.bpm - 128.0).abs() < 1.0 && g.locked, "{g:?}");
    let onsets = |r: &Run, src: Source| r.analysis.snapshot().sources[src as usize].onsets as usize;
    let (kicks, want) = (onsets(&r, Source::Kick), s.kicks.len());
    assert!(
        kicks * 10 > want * 9 && kicks * 10 < want * 11,
        "{kicks} kick onsets for {want} kicks"
    );
    let bassline = Parts {
        bassline: true,
        ..FULL
    };
    let r = run_on(
        &song(&[(128.0, 24, bassline)], 0.5).samples,
        Activation::Model,
    );
    // Three 16ths a beat, each played 65% of the time: ~190 notes in 96 beats.
    let bass = onsets(&r, Source::Bass);
    assert!(
        (want..3 * want).contains(&bass),
        "{bass} bass onsets in {want} beats"
    );
    for seed in 1..=4 {
        let r = run_on(&steady_noise(60.0, false, -40.0, seed), Activation::Model);
        let ran = r.grids.iter().filter(|g| g.bpm > 0.0).count();
        assert_eq!(
            ran, 0,
            "white noise (seed {seed}) ran a grid for {ran} frames"
        );
    }
}

/// The onset model switched on mid-song: its first frame reads the whole
/// spectrum as its rise; as the first row, it's never a peak, so nothing
/// fires before the next hit.
#[test]
fn the_model_switched_on_mid_song_fires_nothing_before_a_hit() {
    let s = song(&[(128.0, 24, FULL)], 0.5);
    let cut = ((s.kicks[19] + 0.083) * SR) as usize / 480 * 480;
    let mut r = run_on(&s.samples[..cut], Activation::Flux);
    r.analysis.set_onset_model(true);
    let before = r.analysis.snapshot().sources;
    feed(&mut r, &s.samples[cut..cut + (0.05 * SR) as usize]);
    let after = r.analysis.snapshot().sources;
    let fired: Vec<u32> = (0..SOURCES - 1)
        .map(|i| after[i].onsets - before[i].onsets)
        .collect();
    assert_eq!(
        fired,
        [0; SOURCES - 1],
        "onsets in the 50 ms after the switch"
    );
}

#[test]
fn hum_and_steady_tones_start_no_grid() {
    let hum: Vec<f32> = {
        let h = |k: f64| tone(40.0, 50.0 * k, -20.0 - 20.0 * (k as f32).log10());
        let parts: Vec<Vec<f32>> = (1..6).map(|k| h(k as f64)).collect();
        (0..parts[0].len())
            .map(|i| parts.iter().map(|p| p[i]).sum())
            .collect()
    };
    for (what, s) in [
        ("60 Hz hum at -40 dBFS", tone(40.0, 60.0, -40.0)),
        ("60 Hz hum at -10 dBFS", tone(40.0, 60.0, -10.0)),
        ("50 Hz hum and harmonics", hum),
        ("10 Hz rumble at -40 dBFS", tone(40.0, 10.0, -40.0)),
        ("10 Hz rumble at -20 dBFS", tone(40.0, 10.0, -20.0)),
        ("a 440 Hz tone", tone(40.0, 440.0, -20.0)),
    ] {
        let r = run(&s);
        let ran = r.grids.iter().filter(|g| g.bpm > 0.0).count();
        let sure = r.grids.iter().map(|g| g.confidence).fold(0.0, f32::max);
        assert_eq!(
            ran, 0,
            "{what} ran a grid for {ran} frames, confidence up to {sure:.2}"
        );
    }
}

#[test]
fn hum_after_the_music_doesnt_take_the_grid() {
    // The set ends on an open input with mains hum: the grid runs out at the
    // set's tempo, less and less sure; the hum's ripple isn't a tempo.
    let mut s = song(&[(126.0, 16, FULL)], 0.5);
    let end = s.samples.len() as f32 / SR;
    s.samples.extend(tone(40.0, 60.0, -40.0));
    let r = run(&s.samples);
    for t in [end + 10.0, end + 20.0] {
        let g = grid_at(&r, t);
        assert!(
            g.bpm == 0.0
                || ((g.bpm - 126.0).abs() < 1.0 && g.confidence < rustjay_core::STABLE_CONFIDENCE),
            "{:.0} s into the hum: {g:?}",
            t - end
        );
    }
}

#[test]
fn one_huge_sample_doesnt_end_onsets_or_grids() {
    // A glitch on the input: one sample near f32::MAX between two sets.
    let set = song(&[(126.0, 16, FULL)], 0.5).samples;
    let mut s = set.clone();
    s[set.len() / 2] = 2e38;
    s.extend(vec![0.0; (6.0 * SR) as usize]);
    let from = s.len() / 480;
    let mut r = run(&s);
    let kicks = |r: &Run| r.analysis.snapshot().sources[Source::Kick as usize].onsets;
    let before = kicks(&r);
    feed(&mut r, &set);
    assert!(
        kicks(&r) - before >= 60,
        "{} Kick onsets after the glitch",
        kicks(&r) - before
    );
    let ran = r.grids[from..].iter().filter(|g| g.bpm > 0.0).count();
    assert!(ran > 2000, "the grid ran {ran} frames on the second set");
}

#[test]
fn silence_stops_the_grid_at_once() {
    let s = song(&[(126.0, 16, FULL), (126.0, 4, SILENCE)], 0.5);
    let r = run(&s.samples);
    assert!(grid_at(&r, s.starts[1] - 0.1).bpm > 0.0);
    assert_eq!(grid_at(&r, s.starts[1] + 1.0).bpm, 0.0);
    // Onset counters don't move in silence either.
    let a = r.analysis.snapshot().sources[Source::Mix as usize].onsets;
    let mut r = r;
    feed(&mut r, &vec![0.0; SR as usize]);
    assert_eq!(
        r.analysis.snapshot().sources[Source::Mix as usize].onsets,
        a
    );
}

#[test]
fn a_grid_that_starts_again_after_a_pause_keeps_one_beat_a_period() {
    // Silence stops the grid; a hats-only intro starts it again.
    let s = song(
        &[
            (126.0, 16, FULL),
            (126.0, 32, SILENCE),
            (126.0, 16, HATS_ONLY),
        ],
        0.5,
    );
    let r = run(&s.samples);
    let beats: Vec<f32> = r
        .beats
        .iter()
        .copied()
        .filter(|t| *t > s.starts[2])
        .collect();
    assert!(beats.len() >= 32, "{} beats in the intro", beats.len());
    let closest = beats
        .windows(2)
        .map(|w| w[1] - w[0])
        .fold(f32::MAX, f32::min);
    assert!(
        closest > 0.5 * 60.0 / 126.0,
        "{} beats in 16 bars, two {:.0} ms apart",
        beats.len(),
        closest * 1e3
    );
}

#[test]
fn silence_leaves_the_tempo_as_it_was() {
    // The tempo comes back after a two-second gap, not at half time first.
    let s = song(
        &[(126.0, 16, FULL), (126.0, 1, SILENCE), (126.0, 16, FULL)],
        0.5,
    );
    let r = run(&s.samples);
    for i in 1..25 {
        let t = s.starts[2] + 0.2 * i as f32;
        let bpm = grid_at(&r, t).bpm;
        assert!(
            bpm == 0.0 || (bpm - 126.0).abs() < 2.0,
            "{bpm} BPM {:.1} s after the gap",
            t - s.starts[2]
        );
    }
    // That gap is a silence drop: the drop is where the beat matters most,
    // so the grid is back with it, not seconds later.
    let drop = s.starts[2];
    let back = r
        .beats
        .iter()
        .filter(|b| (drop..drop + 2.0).contains(*b))
        .count();
    assert!(back >= 3, "{back} beats in the drop's first two seconds");
    // A stopped grid's tempo is still the music's, for a hand to lock.
    let s = song(&[(126.0, 16, FULL), (126.0, 8, SILENCE)], 0.5);
    let mut r = run(&s.samples);
    r.analysis.command(Command::Lock(true));
    let bpm = r.analysis.snapshot().grid.bpm;
    assert!(
        (bpm - 126.0).abs() < 2.0,
        "locked {bpm} after the music stopped"
    );
}

#[test]
fn the_accented_beat_is_the_one() {
    let accent = Parts {
        bass_on_one: true,
        ..FULL
    };
    let s = song(&[(126.0, 32, accent)], 0.5);
    let r = run(&s.samples);
    let ones: Vec<f32> = s.kicks.iter().step_by(4).copied().collect();
    let end = s.kicks.last().unwrap();
    let late: Vec<&f32> = r
        .downbeats
        .iter()
        .filter(|t| **t > 45.0 && *t < end)
        .collect();
    assert!(!late.is_empty());
    for d in late {
        let off = ones.iter().map(|o| (o - d).abs()).fold(f32::MAX, f32::min);
        assert!(
            off < 0.04,
            "downbeat at {d:.2} s isn't on a 1 (nearest {:.0} ms)",
            off * 1e3
        );
    }
}

/// Tap at `at` seconds into `s` with `bpm`, then play the rest.
fn tapped(s: &Song, at: f32, bpm: f32) -> Run {
    let cut = ((at * SR) as usize / 480) * 480;
    let mut r = run(&s.samples[..cut]);
    r.analysis.command(Command::Tap {
        tempo: Some(bpm),
        frame: None,
    });
    feed(&mut r, &s.samples[cut..]);
    r
}

#[test]
fn a_tap_holds_the_beat_until_the_music_drifts_from_it() {
    let s = song(&[(128.0, 24, FULL)], 0.5);
    let beat = 60.0 / 128.0;
    let kick = s.kicks[32]; // 15 s in
    // On the beat: the tap's tempo and phase hold, sure.
    let r = tapped(&s, kick, 128.0);
    let g = grid_at(&r, 44.0);
    assert!(g.bpm == 128.0 && g.confidence == 1.0, "on the beat: {g:?}");
    // 30 ms late, under the drift line: the beats stay where the tap put
    // them, not pulled back onto the kicks.
    let r = tapped(&s, kick + 0.03, 128.0);
    let e = errors(&r, &s.kicks, 20.0, 44.0);
    assert!(
        (median(&e) - 0.03).abs() < 0.008,
        "a tap 30 ms late: beats {:.1} ms off the kicks",
        median(&e) * 1e3
    );
    // On the off-beat: the music drifts from it at once; the tap lets go and
    // the grid goes back to the kicks.
    let r = tapped(&s, kick + beat / 2.0, 128.0);
    let e: Vec<f32> = errors(&r, &s.kicks, 25.0, 44.0)
        .iter()
        .map(|x| x.abs())
        .collect();
    assert!(
        median(&e) < 0.025 && grid_at(&r, 44.0).confidence < 1.0,
        "a tap on the off-beat: beats {:.1} ms off the kicks",
        median(&e) * 1e3
    );
    // The wrong tempo drifts too: back to the music without an unlock.
    let r = tapped(&s, kick, 100.0);
    let g = grid_at(&r, 30.0);
    assert!((g.bpm - 128.0).abs() < 1.0, "a tap at 100 on 128: {g:?}");
}

#[test]
fn a_lock_by_hand_holds_and_unlock_follows_again() {
    let s = song(&[(128.0, 12, FULL)], 0.5);
    let mut r = run(&s.samples);
    // Sure of steady music, the tracker holds the tempo itself; that's not
    // a hand lock (a long silence still stops it).
    let g = r.analysis.snapshot().grid;
    assert!(g.locked && !g.hand_locked, "the tracker's own hold: {g:?}");
    r.analysis.command(Command::Tap {
        tempo: Some(100.0),
        frame: None,
    });
    r.analysis.command(Command::Lock(true));
    feed(&mut r, &song(&[(128.0, 8, FULL)], 0.5).samples);
    let g = r.analysis.snapshot().grid;
    assert!(
        (g.bpm - 100.0).abs() < 0.01 && g.locked && g.hand_locked && g.confidence == 1.0,
        "a lock by hand holds against the music: {g:?}"
    );
    r.analysis.command(Command::Lock(false));
    feed(&mut r, &song(&[(128.0, 12, FULL)], 0.5).samples);
    let g = r.analysis.snapshot().grid;
    assert!(
        (g.bpm - 128.0).abs() < 1.0 && !g.hand_locked,
        "unlocked, back to the music: {g:?}"
    );
}

#[test]
fn a_tap_keeps_running_through_silence() {
    // No music to drift from: a tapped grid drives the LFOs without audio.
    let s = song(&[(128.0, 8, FULL), (128.0, 8, SILENCE)], 0.5);
    let r = tapped(&s, s.starts[1] + 1.0, 120.0);
    let g = grid_at(&r, s.starts[1] + 10.0);
    assert!(g.bpm == 120.0 && g.confidence == 1.0, "{g:?}");
}

/// A kick that decays to silence gives one onset, on the kick, at every
/// common rate: the frame is 21–32 ms at each, where a fixed 1024 samples was
/// 5 ms at 192 kHz and fired through the kick's tail (#363). A kick cut off
/// mid-tone still double-fires on some pitches at any rate (#339).
#[test]
fn kick_onsets_dont_depend_on_the_sample_rate() {
    for rate in [
        8_000.0, 16_000.0, 22_050.0, 32_000.0, 44_100.0, 48_000.0, 88_200.0, 96_000.0, 176_400.0,
        192_000.0,
    ] {
        let (period, kicks) = (60.0 / 128.0, 96);
        let mut samples = vec![0.0f32; ((kicks as f32 * period + 1.0) * rate) as usize];
        for k in 0..kicks {
            let at = (k as f32 * period * rate) as usize;
            let mut ph = 0.0f32;
            for i in 0..(0.6 * rate) as usize {
                let tt = i as f32 / rate;
                ph += std::f32::consts::TAU * (45.0 + 75.0 * (-tt / 0.03).exp()) / rate;
                samples[at + i] += 0.8 * ph.sin() * (-tt / 0.08).exp();
            }
        }
        let mut analysis = Analysis::new(rate);
        let (mut last, mut off) = (0, 0);
        for block in samples.chunks((rate / FPS) as usize) {
            analysis.push(block);
            let s = analysis.snapshot();
            let n = s.sources[Source::Kick as usize].onsets;
            if n != last {
                last = n;
                // Within 40 ms after a kick, the frame's own latency included.
                // A frame is a whole number of samples (221 at 22.05 kHz).
                let t = s.frame as f32 * (rate / FPS).round() / rate;
                if (t + 0.01) % period > 0.05 {
                    off += 1;
                }
            }
        }
        assert!(
            last.abs_diff(kicks) <= 2 && off <= 2,
            "{rate} Hz: {last} kick onsets for {kicks} kicks, {off} off a kick"
        );
    }
}

/// Seconds after `start` from which every downbeat is on one of `ones`.
fn settled(r: &Run, ones: &[f32], start: f32) -> f32 {
    let on_one = |d: &f32| ones.iter().any(|o| (o - d).abs() < 0.04);
    let downs: Vec<f32> = r.downbeats.iter().copied().filter(|d| *d > start).collect();
    match downs.iter().rposition(|d| !on_one(d)) {
        None => 0.0,
        Some(i) => downs.get(i + 1).map_or(f32::INFINITY, |d| d - start),
    }
}

/// The bar's 1 lands within a few bars of a grid starting (#346): a new
/// grid's first alignment needs two bars, not four, and a pause forgets the
/// last track's bar, which out-voted the next track's 1. At 126 BPM it took
/// 13.4 s from a cold start, and 30–38 s after a track and a pause; now
/// 9.5–11.4 s.
#[test]
fn the_downbeat_lands_soon_after_a_start() {
    let accent = Parts {
        bass_on_one: true,
        ..FULL
    };
    let (a, b) = (
        song(&[(126.0, 16, accent)], 0.5),
        song(&[(126.0, 32, accent)], 0.5),
    );
    let beat = 60.0 / 126.0;
    let pause = vec![0.0; (6.0 * SR) as usize];
    let mut cases = vec![("a cold start", vec![], 0), ("a pause", pause.clone(), 0)];
    // The next track cut to put its 1 on each beat of the last one's bar.
    for cut in 0..4 {
        cases.push((
            "a track and a pause",
            [&a.samples[..], &pause].concat(),
            cut,
        ));
    }
    for (after, lead, cut) in cases {
        let start = lead.len() as f32 / SR;
        let skip = cut as f32 * beat;
        let samples = [&lead[..], &b.samples[(skip * SR) as usize..]].concat();
        let ones: Vec<f32> = b
            .kicks
            .iter()
            .step_by(4)
            .map(|k| start + k - skip)
            .collect();
        let settled = settled(&run(&samples), &ones, start);
        assert!(
            settled < 12.0,
            "after {after}, cut {cut}: the downbeat is on the 1 only from {settled:.1} s"
        );
    }
}

/// The first beats a grid is sure of are on the beat: confidence waits for
/// a few supported beats while the phase settles (#347). The first sure beat
/// was 38–140 ms off a kick from a cold start.
#[test]
fn the_first_sure_beats_are_on_the_beat() {
    for bpm in [90.0, 100.0, 126.0, 140.0, 174.0] {
        let s = song(&[(bpm, 16, FULL)], 0.5);
        let r = run(&s.samples);
        let sure = r
            .beats
            .iter()
            .copied()
            .filter(|b| grid_at(&r, *b).confidence >= rustjay_core::STABLE_CONFIDENCE)
            .take(4);
        for b in sure {
            let off = s
                .kicks
                .iter()
                .map(|k| (k - b).abs())
                .fold(f32::MAX, f32::min);
            assert!(
                off < 0.03,
                "{bpm} BPM: a sure beat at {b:.2} s is {:.0} ms off",
                off * 1e3
            );
        }
        // Not sure yet isn't stopped: 0 hides the grid in the GUI and the remote.
        let blank = r.beats.iter().find(|b| grid_at(&r, **b).confidence == 0.0);
        assert!(
            blank.is_none(),
            "{bpm} BPM: a beat at {blank:?} s reads stopped"
        );
    }
}

/// A tap read after its audio lands where it was tapped (#337): the same
/// tap, sent with the frame it fell on 20 frames back, puts the beat 20
/// frames earlier than one taken as "now".
#[test]
fn a_tap_lands_where_it_was_tapped() {
    let s = song(&[(120.0, 12, FULL)], 0.5);
    let phase_after = |frame: Option<f64>| {
        let mut r = run(&s.samples);
        let now = r.analysis.snapshot().frame as f64;
        r.analysis.command(Command::Tap {
            tempo: Some(120.0),
            frame: frame.map(|ago| now - ago),
        });
        feed(&mut r, &vec![0.0; 480]);
        r.analysis.snapshot().grid.phase
    };
    let (now, late) = (phase_after(None), phase_after(Some(20.0)));
    // 20 frames is 0.4 of a beat at 120 BPM.
    assert!(
        (late - now - 0.4).abs() < 0.03,
        "tapped now {now:.2}, 20 frames back {late:.2}"
    );
}

/// A tap moves the beat nearest it, and counts each beat once. Read just
/// after a beat and ahead of the analysis (a key press before its audio is
/// in), it fired that beat again and moved the 1 by a beat; read behind the
/// analysis just before the grid's next beat, it skipped that beat.
#[test]
fn a_tap_counts_each_beat_once() {
    let bpm = 126.0;
    let accent = Parts {
        bass_on_one: true,
        ..FULL
    };
    let s = song(&[(bpm, 24, accent)], 0.5);
    let tau = 60.0 * FPS / bpm;
    let ones: Vec<f32> = s.kicks.iter().step_by(4).copied().collect();
    for late in [true, false] {
        let mut blocks = s.samples.chunks(480);
        let mut r = run(&[]);
        // 15 s in, a beat has just fired.
        for block in blocks.by_ref() {
            let before = r.beats.len();
            feed(&mut r, block);
            if r.beats.len() > before && *r.beats.last().unwrap() > 15.0 {
                break;
            }
        }
        if !late {
            // Just before the next.
            for block in blocks.by_ref().take(tau as usize - 5) {
                feed(&mut r, block);
            }
        }
        let now = r.analysis.snapshot().frame as f64;
        let frame = if late { now + 0.5 } else { now - 1.0 };
        r.analysis.command(Command::Tap {
            tempo: Some(bpm),
            frame: Some(frame),
        });
        for block in blocks.by_ref().take(400) {
            feed(&mut r, block);
        }
        let t = now as f32 / FPS;
        let near: Vec<f32> = r.beats.iter().copied().filter(|b| *b > t - 2.0).collect();
        let gaps: Vec<f32> = near.windows(2).map(|w| (w[1] - w[0]) * FPS / tau).collect();
        assert!(
            gaps.iter().all(|g| (0.5..1.5).contains(g)),
            "tapped {}: beat gaps (in beats) {gaps:.2?}",
            if late { "ahead" } else { "behind" }
        );
        let downs = r.downbeats.iter().filter(|d| **d > t);
        // On the 1, give or take what the tap moved it.
        let on_one = |d: &&f32| ones.iter().any(|o| (o - **d).abs() < 0.25 * tau / FPS);
        assert!(
            downs.clone().all(|d| on_one(&d)),
            "tapped {}: downbeats {:.2?}, ones near {:.2?}",
            if late { "ahead" } else { "behind" },
            downs.collect::<Vec<_>>(),
            ones.iter().filter(|o| **o > t).take(3).collect::<Vec<_>>()
        );
    }
}

/// A tap from beats back folds onto the beat now: the same grid as one from
/// less than a beat back, with no burst of beats to catch up. With no tempo
/// the music's onsets steer the next beat, from a beat after the tap.
#[test]
fn a_tap_beats_back_folds_without_a_burst() {
    let s = song(&[(120.0, 12, FULL)], 0.5);
    let tau = 0.5 * FPS as f64;
    let cut = 1510 * 480;
    let after = |tempo: Option<f32>, ago: f64| {
        let mut r = run(&s.samples[..cut]);
        let tap = r.analysis.snapshot().frame as f64 - ago;
        let beats = r.analysis.snapshot().grid.beats;
        r.analysis.command(Command::Tap {
            tempo,
            frame: Some(tap),
        });
        let fired = r.beats.len();
        feed(&mut r, &s.samples[cut..cut + 480 * 80]);
        let g = r.analysis.snapshot().grid;
        // The first beat after the tap, in frames from it.
        let next = r.beats[fired..]
            .first()
            .map(|b| *b as f64 * FPS as f64 - tap);
        (g.phase, g.beats.wrapping_sub(beats), next)
    };
    let (near, far) = (
        after(Some(120.0), 20.0),
        after(Some(120.0), 20.0 + 2.0 * tau),
    );
    assert!(
        (near.0 - far.0).abs() < 0.03 && near.1 == far.1,
        "20 frames back {near:?}, two beats more {far:?}"
    );
    // A frame far off the analysis (`Command` is public) is "now".
    for ago in [1e20, -1e20, f64::MAX, -f64::MAX] {
        let (_, beats, _) = after(Some(120.0), ago);
        assert!(
            (1..=2).contains(&beats),
            "{beats} beats after a tap {ago} back"
        );
    }
    // Read before its audio (ahead of the analysis) too.
    for ago in [20.0, -10.0] {
        let (_, _, next) = after(None, ago);
        assert!(
            next.is_some_and(|f| (f - tau).abs() <= 2.0),
            "no tempo, {ago} frames back: the next beat {next:?} frames after the tap, not {tau}"
        );
    }
}

/// A tap that starts a stopped grid, read a while after it was made, puts
/// the first beat a beat after the tap: the grid's start point isn't a beat
/// counted. Read over half a beat late, the first came two beats on (#383).
#[test]
fn a_late_tap_that_starts_a_grid_beats_a_beat_on() {
    for ago in [10.0, 30.0, 45.0] {
        let mut r = run(&vec![0.0; 480 * 100]);
        let tap = r.analysis.snapshot().frame as f64 - ago;
        r.analysis.command(Command::Tap {
            tempo: Some(120.0),
            frame: Some(tap),
        });
        let fired = r.beats.len();
        feed(&mut r, &vec![0.0; 480 * 120]);
        let next = r.beats[fired..]
            .first()
            .map(|b| *b as f64 * FPS as f64 - tap);
        assert!(
            next.is_some_and(|f| (f - 50.0).abs() <= 1.5),
            "read {ago} frames late: the first beat {next:?} frames after the tap"
        );
    }
}

/// A tap moves the beat nearest it, even right after another tap: a double
/// tap (a pad that bounces, a double click) adds no beat, and a tap read a
/// few frames before its audio fires its beat at the tap, not when it's
/// read. Counting every tap after a tapped beat as a new one did both, and
/// a double tap moved the 1 for as long as the lock held (#385's review).
#[test]
fn a_double_tap_adds_no_beat_and_an_early_read_waits() {
    let tap = |r: &mut Run, frame: f64| {
        r.analysis.command(Command::Tap {
            tempo: Some(120.0),
            frame: Some(frame),
        })
    };
    // A grid at 120 BPM, its last beat at `first`.
    let start = |r: &mut Run| {
        let first = r.analysis.snapshot().frame as f64;
        tap(r, first);
        first
    };
    let mut r = run(&vec![0.0; 480 * 100]);
    let first = start(&mut r);
    feed(&mut r, &vec![0.0; 480 * 5]);
    let beats = r.analysis.snapshot().grid.beats;
    tap(&mut r, first + 3.0);
    feed(&mut r, &vec![0.0; 480 * 30]);
    assert_eq!(
        r.analysis.snapshot().grid.beats,
        beats,
        "a tap 3 frames after a tapped beat"
    );

    let mut r = run(&vec![0.0; 480 * 100]);
    let first = start(&mut r);
    feed(&mut r, &vec![0.0; 480 * 45]);
    // A beat on, 2 frames early, read 3 frames before the analysis gets there.
    let fired = r.beats.len();
    tap(&mut r, first + 48.0);
    feed(&mut r, &vec![0.0; 480 * 10]);
    let at = r.beats[fired..]
        .first()
        .map(|b| *b as f64 * FPS as f64 - first);
    assert!(
        at.is_some_and(|f| f >= 48.0),
        "a tap 48 frames on, read at 45: its beat {at:?} frames on"
    );
}

/// After an intro with no bar accent, the 1 lands soon after the accent
/// comes in, wherever the grid's own count put it: the intro's flat bars
/// don't count as the 1 holding, which made the first move need 4 bars
/// rather than 2 (#382). At 120 BPM it took up to 18 s; now 14.
#[test]
fn after_a_flat_intro_the_1_lands_soon() {
    let accent = Parts {
        bass_on_one: true,
        ..FULL
    };
    let s = song(&[(120.0, 4, FULL), (120.0, 32, accent)], 0.5);
    let beat = 0.5;
    for cut in 0..4 {
        let skip = cut as f32 * beat;
        let r = run(&s.samples[(skip * SR) as usize..]);
        let start = s.starts[1] - skip;
        let ones: Vec<f32> = s.kicks.iter().step_by(4).map(|k| k - skip).collect();
        let settled = settled(&r, &ones, start);
        assert!(
            settled < 15.0,
            "cut {cut}: the 1 is right only {settled:.1} s after the accent comes in"
        );
    }
}

/// The tracker and the source onsets take the model apart: the onset switch
/// doesn't move the flux tracker's beats, and the beat model doesn't move
/// the bands' onsets.
#[test]
fn the_tracker_and_the_onsets_take_the_model_apart() {
    let bassline = Parts {
        bassline: true,
        ..FULL
    };
    let s = song(&[(128.0, 16, bassline)], 0.5);
    let go = |activation, onsets: bool| {
        let mut analysis = Analysis::new(SR);
        analysis.set_activation(activation);
        analysis.set_onset_model(onsets);
        let mut r = Run {
            grids: Vec::new(),
            beats: Vec::new(),
            downbeats: Vec::new(),
            analysis,
        };
        feed(&mut r, &s.samples);
        (r.beats, r.analysis.snapshot().sources.map(|x| x.onsets))
    };
    let (flux_beats, bands) = go(Activation::Flux, false);
    let (beats, heads) = go(Activation::Flux, true);
    assert_eq!(
        beats, flux_beats,
        "the onset model moved the flux tracker's beats"
    );
    let bass = Source::Bass as usize;
    assert!(
        heads[bass] > 0 && bands[bass] == 0,
        "bass onsets: {} from the heads, {} from the bands",
        heads[bass],
        bands[bass]
    );
    let (model_alone, onsets) = go(Activation::Model, false);
    assert_eq!(onsets, bands, "the beat model moved the bands' onsets");
    // The beat model on its own still tracks on the model.
    let (model_both, _) = go(Activation::Model, true);
    assert_eq!(
        model_alone, model_both,
        "the onset switch moved the model tracker"
    );
    assert_ne!(
        model_alone, flux_beats,
        "the beat model alone tracked on the flux"
    );
}
