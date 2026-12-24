//! The analysis core: mono samples in, a [`Snapshot`] out. No threads, no
//! audio device, no allocation after [`Analysis::new`] (or
//! [`Analysis::set_activation`], which loads the model), so tests, offline
//! evaluation and the audio thread all drive the same code.
//!
//! Frames are 21–32 ms (Hann; 1024 samples at 44.1 and 48 kHz) every
//! `sample_rate / 100` samples, whatever the rate. Features are 80 log-mel
//! bands, `ln(1 + mel(|X|))`, with the filterbank built for the actual rate. The beat activation is spectral flux
//! (the rise in each band, summed): full-band plus the kick band, each over
//! its own running mean, so it reads the same at any volume. Or, with
//! [`Activation::Model`], the learned model's heads ([`crate::model`]), each
//! over its running mean too, so the tracker reads both in the same units.

use std::f32::consts::TAU;
use std::sync::Arc;

use realfft::{RealFftPlanner, RealToComplex};
use rustfft::num_complex::Complex;

use crate::model::{HEADS, Head, Model};
use crate::tracker::Tracker;
pub use crate::tracker::{Command, FPS, Grid};

/// The frame at 44.1 and 48 kHz, what the model was trained on; the mel
/// magnitudes are scaled as if every frame were this long.
const WIN_48K: usize = 1024;

/// The frame length for `sample_rate`: 1024 samples scaled to the rate, up
/// to a power of two, so 21–32 ms (1024 at 44.1 and 48 kHz, as before; 4096
/// at 176.4 and 192). A fixed 1024 was 5.3 ms at 192 kHz, shorter than a
/// cycle of a kick, so the kick band followed the waveform and fired through
/// its tail (#363).
fn window_len(sample_rate: f32) -> usize {
    let samples = WIN_48K as f32 * sample_rate / 48_000.0;
    // Clamped first: an infinite or huge rate mustn't overflow the shift.
    let exp = samples.clamp(64.0, 8192.0).log2().ceil() as u32;
    1 << exp.min(13)
}
const MEL_BANDS: usize = 80;
const MEL_LO: f32 = 30.0;
const MEL_HI: f32 = 17_000.0;
/// Frame RMS below this (−60 dBFS) is silence.
const SILENCE_RMS: f32 = 1e-3;
/// How much of the beat folds survives a frame: ~4 s.
const FOLD_KEEP: f32 = 0.9975;

/// The sources the analysis reports, in [`Snapshot::sources`] order.
///
/// From DSP these are frequency-band stand-ins: Kick ≤ 150 Hz, Snare 1–4 kHz,
/// Hats ≥ 6 kHz, Bass ≤ 250 Hz, Other 250 Hz–6 kHz. Mix is the whole signal.
/// With [`Activation::Model`], Kick, Snare (and clap), Hats and Bass onsets are
/// the model's; levels stay the bands'.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Kick = 0,
    Snare = 1,
    Hats = 2,
    Bass = 3,
    Other = 4,
    Mix = 5,
}

pub const SOURCES: usize = 6;

/// One source at one analysis frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SourceSignal {
    /// 0–1. For a source, its loudness relative to the mix (−30 dB → 0, the
    /// whole mix → 1); for Mix, its loudness relative to its recent peak.
    pub level: f32,
    /// Every onset counts one; compare with the last value seen.
    pub onsets: u32,
}

/// Everything the analysis knows after its latest frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub sources: [SourceSignal; SOURCES],
    pub grid: Grid,
    /// Analysis frames since start ([`FPS`] per second).
    pub frame: u64,
}

/// Onsets in one activation: a local peak that clears its running mean,
/// at two heights. Twice the mean is an onset. `strict` times it is a hit the
/// tracker may start a grid on: steady noise's peaks clear twice its mean
/// several times a second, but rarely `strict` times. (A stricter onset to
/// report cost real hits in dense music, whose hits raise the mean.)
struct Peaks {
    prev: f32,
    prev2: f32,
    mean: f32,
    /// Frames since each height last fired: twice the mean, then `strict`.
    since: [u32; 2],
    refractory: u32,
    floor: f32,
    strict: f32,
}

impl Peaks {
    fn new(refractory_s: f32, floor: f32, strict: f32) -> Self {
        Self {
            prev: 0.0,
            prev2: 0.0,
            mean: 0.0,
            since: [u32::MAX; 2],
            refractory: (refractory_s * FPS) as u32,
            floor,
            strict,
        }
    }

    /// Feed one value; whether the previous one was an onset at each height
    /// (one frame late, because a peak is only a peak once the next value is
    /// lower).
    fn step(&mut self, x: f32) -> [bool; 2] {
        let p = self.prev;
        let peak = p > self.prev2 && p >= x && p > self.floor;
        let mut fire = [false; 2];
        for ((f, since), m) in fire.iter_mut().zip(&mut self.since).zip([2.0, self.strict]) {
            *f = peak && p > self.mean * m && *since >= self.refractory;
            *since = if *f { 0 } else { since.saturating_add(1) };
        }
        // One huge sample makes the flux infinite: kept, it would make the
        // mean infinite, then NaN, and no onset would fire again.
        if p.is_finite() {
            self.mean += (p - self.mean) * 0.02;
        }
        self.prev2 = p;
        self.prev = x;
        fire
    }
}

/// What turns the frames into the tracker's activations and the Kick, Snare,
/// Hats and Bass onsets. Mix onsets and every level are DSP either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Activation {
    /// Spectral flux in frequency bands. Bass has no onsets.
    #[default]
    Flux,
    /// The learned model.
    Model,
}

/// A head's running mean, under which nothing counts: a model's
/// probabilities hover near zero between events, and in silence or noise.
const HEAD_FLOOR: f32 = 0.05;

/// A head's peaks as rustjay-audio-model's `train.py` picks them (and its
/// thresholds were tuned): a row over the threshold, at least the row before
/// and above the row after, `gap` or more rows after the last peak. Never the
/// first row, which has no row before.
#[derive(Clone, Copy)]
struct HeadPeak {
    prev2: f32,
    prev: f32,
    /// Rows from the last peak to the row being judged.
    since: u32,
    rows: u32,
}

impl HeadPeak {
    const NEW: Self = Self {
        prev2: 0.0,
        prev: 0.0,
        since: u32::MAX,
        rows: 0,
    };

    /// Feed a row; whether the row before it was a peak.
    fn step(&mut self, p: f32, threshold: f32, gap: u32) -> bool {
        let c = self.prev;
        let fire = self.rows >= 2 && c >= self.prev2 && c > p && c > threshold && self.since >= gap;
        self.since = if fire {
            1
        } else {
            self.since.saturating_add(1)
        };
        self.rows = self.rows.saturating_add(1);
        (self.prev2, self.prev) = (c, p);
        fire
    }
}

/// The model, and what the analysis reads from it.
struct Learned {
    model: Model,
    peaks: [HeadPeak; HEADS],
    means: [f32; HEADS],
}

impl Learned {
    /// One frame: each head over its running mean, and whether each head's
    /// previous frame was a peak.
    fn step(&mut self, log_mel: &[f32]) -> ([f32; HEADS], [bool; HEADS]) {
        let p = self.model.step(log_mel);
        let (mut norm, mut fired) = ([0.0; HEADS], [false; HEADS]);
        for k in 0..HEADS {
            fired[k] = self.peaks[k].step(p[k], self.model.thresholds[k], self.model.gaps[k]);
            self.means[k] += (p[k] - self.means[k]) * 0.005;
            norm[k] = p[k] / self.means[k].max(HEAD_FLOOR);
        }
        (norm, fired)
    }
}

/// A group of mel bands.
#[derive(Clone, Copy)]
struct Group {
    lo: f32,
    hi: f32,
}

const KICK: Group = Group { lo: 0.0, hi: 150.0 };
const SNARE: Group = Group {
    lo: 1_000.0,
    hi: 4_000.0,
};
const HATS: Group = Group {
    lo: 6_000.0,
    hi: f32::MAX,
};
const BASS: Group = Group { lo: 0.0, hi: 250.0 };
const OTHER: Group = Group {
    lo: 250.0,
    hi: 6_000.0,
};

pub struct Analysis {
    hop: usize,
    /// The frame length ([`window_len`]).
    win: usize,
    /// Scales the spectrum's magnitudes to what a `WIN_48K` frame gives.
    norm: f32,
    ring: Vec<f32>,
    pos: usize,
    since_hop: usize,
    window: Vec<f32>,
    fft: Arc<dyn RealToComplex<f32>>,
    frame_buf: Vec<f32>,
    spectrum: Vec<Complex<f32>>,
    scratch: Vec<Complex<f32>>,
    /// Per mel band: first FFT bin and its triangle weights.
    mel: Vec<(usize, Vec<f32>)>,
    centers: Vec<f32>,
    mel_lin: Vec<f32>,
    log_mel: Vec<f32>,
    prev_log_mel: Vec<f32>,
    /// Kick, snare, hats, mix: flux onsets.
    peaks: [Peaks; 4],
    /// The Kick onsets reported, on the widened kick flux.
    kick_onsets: Peaks,
    mix_flux_mean: f32,
    kick_flux_mean: f32,
    /// Kick and mix onsets folded onto the beat period: each leaky sum of
    /// above-average activation, turned by the beat's phase, and not.
    folds: [(Complex<f32>, f32); 2],
    beat_angle: f32,
    /// A leaky mean of the kick activation: ~1 while the kick band plays.
    kick_level: f32,
    /// How far the kick band carries the beat (1) rather than the mix (0).
    kick_trust: f32,
    low_mean: f32,
    mix_peak: f32,
    learned: Option<Learned>,
    tracker: Tracker,
    snapshot: Snapshot,
}

impl Analysis {
    pub fn new(sample_rate: f32) -> Self {
        let mut planner = RealFftPlanner::<f32>::new();
        let win = window_len(sample_rate);
        let fft = planner.plan_fft_forward(win);
        let scratch = fft.make_scratch_vec();
        let (mel, centers) = mel_bank(sample_rate, win);
        let floor = |g: Group| {
            0.05 * centers
                .iter()
                .filter(|c| (g.lo..g.hi).contains(*c))
                .count()
                .max(1) as f32
        };
        // Hits come from the kick band and the mix. The kick band's mel bands
        // are one or two FFT bins wide, so its flux swings furthest on noise:
        // on white or brown noise its peaks clear 4x its mean ~100 times a
        // minute, 6x a few times. The mix's don't clear 3x.
        let peaks = [
            Peaks::new(0.10, floor(KICK), 6.0),
            Peaks::new(0.08, floor(SNARE), f32::INFINITY),
            Peaks::new(0.05, floor(HATS), f32::INFINITY),
            Peaks::new(
                0.05,
                floor(Group {
                    lo: 0.0,
                    hi: f32::MAX,
                }),
                3.0,
            ),
        ];
        let kick_onsets = Peaks::new(0.10, floor(KICK), 6.0);
        Self {
            hop: ((sample_rate / FPS).round() as usize).max(1),
            win,
            norm: WIN_48K as f32 / win as f32,
            ring: vec![0.0; win],
            pos: 0,
            since_hop: 0,
            window: (0..win)
                .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / win as f32).cos())
                .collect(),
            fft,
            frame_buf: vec![0.0; win],
            spectrum: vec![Complex::new(0.0, 0.0); win / 2 + 1],
            scratch,
            mel,
            centers,
            mel_lin: vec![0.0; MEL_BANDS],
            log_mel: vec![0.0; MEL_BANDS],
            prev_log_mel: vec![0.0; MEL_BANDS],
            peaks,
            kick_onsets,
            mix_flux_mean: 0.0,
            kick_flux_mean: 0.0,
            folds: [(Complex::new(0.0, 0.0), 0.0); 2],
            beat_angle: 0.0,
            kick_level: 0.0,
            kick_trust: 1.0,
            low_mean: 0.0,
            mix_peak: 0.0,
            learned: None,
            tracker: Tracker::new(),
            snapshot: Snapshot::default(),
        }
    }

    /// Feed mono samples. Analyses a frame every hop; returns how many.
    pub fn push(&mut self, samples: &[f32]) -> usize {
        let mut frames = 0;
        for &s in samples {
            self.ring[self.pos] = s;
            self.pos = (self.pos + 1) % self.win;
            self.since_hop += 1;
            if self.since_hop == self.hop {
                self.since_hop = 0;
                self.analyse();
                frames += 1;
            }
        }
        frames
    }

    pub fn command(&mut self, cmd: Command) {
        self.tracker.command(cmd);
        self.snapshot.grid = self.tracker.grid();
    }

    /// Switch what reads the frames. The tracker keeps its history: for a
    /// few seconds it holds the other activation's frames, in the same units.
    /// Loads the model (allocates) when it isn't loaded.
    pub fn set_activation(&mut self, activation: Activation) {
        self.learned = match activation {
            Activation::Flux => None,
            Activation::Model if self.learned.is_some() => self.learned.take(),
            Activation::Model => Some(Learned {
                model: Model::new(),
                peaks: [HeadPeak::NEW; HEADS],
                means: [0.0; HEADS],
            }),
        };
    }

    pub fn activation(&self) -> Activation {
        if self.learned.is_some() {
            Activation::Model
        } else {
            Activation::Flux
        }
    }

    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// The latest frame's 80 log-mel bands, `ln(1 + mel(|X|))`: what a learned
    /// activation reads (AUDIO_ML M2), and what rustjay-audio-model's
    /// `features.py` has to match.
    pub fn log_mel_frame(&self) -> &[f32] {
        // Swapped into `prev_log_mel` at the end of each frame.
        &self.prev_log_mel
    }

    fn analyse(&mut self) {
        // `pos` is the oldest sample.
        let mut energy = 0.0;
        for i in 0..self.win {
            let s = self.ring[(self.pos + i) % self.win];
            energy += s * s;
            self.frame_buf[i] = s * self.window[i];
        }
        let rms = (energy / self.win as f32).sqrt();
        let silent = rms < SILENCE_RMS;
        if self
            .fft
            .process_with_scratch(&mut self.frame_buf, &mut self.spectrum, &mut self.scratch)
            .is_err()
        {
            return;
        }
        for (b, (start, w)) in self.mel.iter().enumerate() {
            let e: f32 = w
                .iter()
                .zip(&self.spectrum[*start..])
                .map(|(w, c)| w * c.norm())
                .sum::<f32>()
                * self.norm;
            self.mel_lin[b] = e;
            self.log_mel[b] = e.ln_1p();
        }

        // `widen`: each band against the most it or a neighbour held a frame
        // ago (SuperFlux, Böck & Widmer 2013). A kick cut off mid-tone
        // splatters into the bands beside its pitch, which read as a second
        // onset, depending on where its pitch fell among the bins (#339).
        let flux = |g: Group, widen: bool, a: &Self| -> f32 {
            let before = &a.prev_log_mel;
            let last = before.len() - 1;
            (0..=last)
                .filter(|&b| (g.lo..g.hi).contains(&a.centers[b]))
                .map(|b| {
                    let was = if widen {
                        before[b.saturating_sub(1)..=(b + 1).min(last)]
                            .iter()
                            .fold(before[b], |m, v| m.max(*v))
                    } else {
                        before[b]
                    };
                    (a.log_mel[b] - was).max(0.0)
                })
                .sum()
        };
        let all = Group {
            lo: 0.0,
            hi: f32::MAX,
        };
        let fluxes = [
            flux(KICK, false, self),
            flux(SNARE, false, self),
            flux(HATS, false, self),
            flux(all, false, self),
        ];
        // ponytail: only the reported Kick onsets read the widened flux
        // (against the rendered kick stems, F1 0.466 -> 0.503 on 30 training
        // renders). The tracker's thresholds were tuned on the plain one, and
        // the widened flux broke them (a 12/8 groove, a tempo case, steady
        // noise starting a grid); moving the tracker to it is a retune.
        let kick_onset = self.kick_onsets.step(flux(KICK, true, self))[0];
        let learned = self.learned.as_mut().map(|l| l.step(&self.log_mel));
        std::mem::swap(&mut self.log_mel, &mut self.prev_log_mel);

        let n = &mut self.snapshot;
        let mut fired = [[false; 2]; 4];
        for (i, (p, f)) in self.peaks.iter_mut().zip(fluxes).enumerate() {
            let source = [Source::Kick, Source::Snare, Source::Hats, Source::Mix][i];
            fired[i] = p.step(f);
            let on = if i == 0 { kick_onset } else { fired[i][0] };
            if on && (learned.is_none() || source == Source::Mix) {
                let o = &mut n.sources[source as usize].onsets;
                *o = o.wrapping_add(1);
            }
        }
        if let Some((_, on)) = learned {
            for (head, source) in [
                (Head::Kick, Source::Kick),
                (Head::Snare, Source::Snare),
                (Head::Hats, Source::Hats),
                (Head::Bass, Source::Bass),
            ] {
                if on[head as usize] {
                    let o = &mut n.sources[source as usize].onsets;
                    *o = o.wrapping_add(1);
                }
            }
        }

        // Each activation over its own running mean: volume-independent.
        let (kick, mix) = (fluxes[0], fluxes[3]);
        self.kick_flux_mean += (kick - self.kick_flux_mean) * 0.005;
        self.mix_flux_mean += (mix - self.mix_flux_mean) * 0.005;
        let kick_n = kick / self.kick_flux_mean.max(self.peaks[0].floor);
        let mix_n = mix / self.mix_flux_mean.max(self.peaks[3].floor);
        // Only above-average activity places beats: a breakdown's residue
        // mustn't creep into the phase while the score decays.
        let (kick_on, mix_on) = ((kick_n - 1.0).max(0.0), (mix_n - 1.0).max(0.0));
        // Which band carries the beat: the one whose onsets fall at one phase
        // of the beat (four-on-the-floor kicks), not spread over it (a
        // syncopated bassline). Weighed only while the kick band plays (its
        // activation averages ~1, ~0 in a breakdown), so a breakdown keeps
        // the weight it had. ponytail: a two-band vote that assumes the kick
        // band unless the mix wins (music with no low end never weighs it); a
        // learned beat activation (AUDIO_ML M2) replaces it.
        self.kick_level += (kick_n - self.kick_level) * 0.01;
        let bpm = self.tracker.grid().bpm;
        if bpm > 0.0 && self.kick_level > 0.5 {
            self.beat_angle = (self.beat_angle + TAU * bpm / 60.0 / FPS) % TAU;
            let turn = Complex::from_polar(1.0, -self.beat_angle);
            for (f, on) in self.folds.iter_mut().zip([kick_on, mix_on]) {
                f.0 = f.0 * FOLD_KEEP + turn * on;
                f.1 = f.1 * FOLD_KEEP + on;
            }
            let [kick, mix] = self.folds.map(|(z, s)| z.norm() / s.max(1e-6));
            let target = if kick >= mix { 1.0 } else { 0.0 };
            self.kick_trust += (target - self.kick_trust) * 0.01;
        }
        let w = self.kick_trust;

        let mut low = 0.0;
        let total: f32 = self.mel_lin.iter().sum();
        for (source, g) in [
            (Source::Kick, KICK),
            (Source::Snare, SNARE),
            (Source::Hats, HATS),
            (Source::Bass, BASS),
            (Source::Other, OTHER),
        ] {
            let e: f32 = self
                .centers
                .iter()
                .zip(&self.mel_lin)
                .filter(|(c, _)| (g.lo..g.hi).contains(*c))
                .map(|(_, e)| e)
                .sum();
            if source == Source::Bass {
                low = e;
            }
            n.sources[source as usize].level = if silent || total <= 0.0 || e <= 0.0 {
                0.0
            } else {
                (1.0 + 20.0 * (e / total).log10() / 30.0).clamp(0.0, 1.0)
            };
        }
        // ponytail: a peak that halves in ~7 s — a slow AGC, not loudness.
        self.mix_peak = rms.max(self.mix_peak * 0.999);
        n.sources[Source::Mix as usize].level = if silent { 0.0 } else { rms / self.mix_peak };

        // The bar's accent: low-end energy over its running mean. A bass note
        // on the 1 outlasts the kick; flux barely sees it under the kick.
        self.low_mean += (low - self.low_mean) * 0.005;
        // The tempo from the whole mix, plus half the kick: in the mix a kick
        // and an off-beat hat are one eighth-note pulse, where a beat and a
        // half lines up as well as a beat (150 BPM read as 100). Not all of
        // it, or a busy syncopated bassline sets the tempo. Centred, and only
        // while the kick band plays, so a breakdown can't step the input.
        // ponytail: a fixed half, tuned on synthetic patterns; M1's renders
        // can tune it, M2's learned activation replaces it.
        let kick_tempo = if self.kick_level > 0.5 {
            0.5 * w * (kick_n - 1.0)
        } else {
            0.0
        };
        let (act, beat_act, pulse, onset) = match learned {
            None => (
                mix_n + kick_tempo,
                w * kick_on + (1.0 - w) * mix_on,
                if self.kick_level > 0.5 { kick_on } else { 0.0 },
                fired[0][0] || fired[3][0],
            ),
            // The model's beat head is the beat (its tempo and phase), its
            // kick the pulse. The bar's accent and the clear hits that start a
            // grid stay DSP: r3c's downbeat head found the 1 worse than the low
            // end did (eval renders' downbeat F 0.11 against 0.30), and the
            // kick and snare heads fire on steady white noise.
            Some((h, on)) => {
                let above = |k: Head| (h[k as usize] - 1.0).max(0.0);
                let [_, _, kick, snare, hats, bass] = on;
                (
                    h[Head::Beat as usize],
                    above(Head::Beat),
                    above(Head::Kick),
                    kick || snare || hats || bass,
                )
            }
        };
        self.tracker.step(
            act,
            beat_act,
            pulse,
            low / self.low_mean.max(1e-6),
            onset,
            // Not in the first second: the onset means start from nothing, so
            // the first second of noise is all hits.
            (fired[0][1] || fired[3][1]) && n.frame >= FPS as u64,
            silent,
        );

        n.grid = self.tracker.grid();
        n.frame += 1;
    }
}

/// Triangular mel filters over the FFT bins for this sample rate, and their
/// centre frequencies. A band narrower than a bin takes its nearest bin.
fn mel_bank(sample_rate: f32, win: usize) -> (Vec<(usize, Vec<f32>)>, Vec<f32>) {
    let to_mel = |f: f32| 2595.0 * (1.0 + f / 700.0).log10();
    let to_hz = |m: f32| 700.0 * (10f32.powf(m / 2595.0) - 1.0);
    let (lo, hi) = (to_mel(MEL_LO), to_mel(MEL_HI.min(sample_rate / 2.0)));
    let edges: Vec<f32> = (0..MEL_BANDS + 2)
        .map(|i| to_hz(lo + (hi - lo) * i as f32 / (MEL_BANDS + 1) as f32))
        .collect();
    let bin_hz = sample_rate / win as f32;
    let filters = (0..MEL_BANDS)
        .map(|b| {
            let (l, c, r) = (edges[b], edges[b + 1], edges[b + 2]);
            let first = (l / bin_hz).ceil() as usize;
            let last = ((r / bin_hz).floor() as usize).min(win / 2);
            let w: Vec<f32> = (first..=last)
                .map(|k| {
                    let f = k as f32 * bin_hz;
                    let t = if f <= c {
                        (f - l) / (c - l)
                    } else {
                        (r - f) / (r - c)
                    };
                    t.max(0.0)
                })
                .collect();
            if w.iter().any(|&x| x > 0.0) {
                (first, w)
            } else {
                (((c / bin_hz).round() as usize).min(win / 2), vec![1.0])
            }
        })
        .collect();
    (filters, edges[1..=MEL_BANDS].to_vec())
}

#[cfg(test)]
mod tests {
    use super::HeadPeak;

    fn pick(a: &[f32], threshold: f32, gap: u32) -> Vec<usize> {
        let mut p = HeadPeak::NEW;
        (0..a.len())
            .filter(|&i| p.step(a[i], threshold, gap))
            .map(|i| i - 1)
            .collect()
    }

    fn rows(n: usize, at: &[(usize, f32)]) -> Vec<f32> {
        let mut a = vec![0.0; n];
        for &(i, v) in at {
            a[i] = v;
        }
        a
    }

    /// The cases rustjay-audio-model's `train.py` keeps.
    #[test]
    fn head_peaks_as_train_py_picks_them() {
        // train.py --check's: a smaller peak inside the gap goes.
        let a = rows(100, &[(10, 0.9), (12, 0.8), (50, 0.6)]);
        assert_eq!(pick(&a, 0.5, 5), [10, 50]);
        // Exactly `gap` rows apart, both stay.
        assert_eq!(pick(&rows(30, &[(10, 0.9), (13, 0.9)]), 0.5, 3), [10, 13]);
        // Not the first row; a plateau's last row; nothing at the threshold.
        let a = rows(40, &[(0, 0.9), (20, 0.9), (21, 0.9), (30, 0.5)]);
        assert_eq!(pick(&a, 0.5, 3), [21]);
    }
}
