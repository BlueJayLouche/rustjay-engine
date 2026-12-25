//! The learned activation (AUDIO_ML M2): rustjay-audio-model's causal CNN and
//! GRU, run one analysis frame at a time with no allocation after [`Model::new`].
//!
//! Input is a frame's 80 log-mel bands and their rise from the frame before
//! (the first frame's against zeros). Three conv blocks (3×3, causal in time:
//! each keeps its last two input frames; BatchNorm folded into the weights at
//! export; ELU; max-pool over frequency) feed a GRU; one linear layer and a
//! sigmoid turn its state into six probabilities, in [`Head`] order.
//!
//! The weights are `model/beat.bin`, written by rustjay-audio-model's
//! `export.py`; `model/README.md` says which run, and what it was trained on.

const WEIGHTS: &[u8] = include_bytes!("../model/beat.bin");

/// The model's outputs, in their order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Head {
    Beat = 0,
    Downbeat = 1,
    Kick = 2,
    Snare = 3,
    Hats = 4,
    Bass = 5,
}

pub const HEADS: usize = 6;

/// One causal 3×3 conv block over (channels × bands) frames.
struct Conv {
    c_in: usize,
    c_out: usize,
    bands: usize,
    w: Vec<f32>,
    b: Vec<f32>,
    /// The input two frames back, then one.
    past: [Vec<f32>; 2],
    /// One output channel before pooling.
    row: Vec<f32>,
    /// (c_out × bands / 2), pooled.
    out: Vec<f32>,
}

impl Conv {
    fn step(&mut self, x: &[f32]) {
        let (n, c_in) = (self.bands, self.c_in);
        let frames = [&self.past[0][..], &self.past[1][..], x];
        for o in 0..self.c_out {
            for f in 0..n {
                let mut acc = self.b[o];
                for i in 0..c_in {
                    for (dt, frame) in frames.iter().enumerate() {
                        let w = &self.w[((o * c_in + i) * 3 + dt) * 3..][..3];
                        let x = &frame[i * n..][..n];
                        // Frequency padding of one zero band each side.
                        if f > 0 {
                            acc += w[0] * x[f - 1];
                        }
                        acc += w[1] * x[f];
                        if f + 1 < n {
                            acc += w[2] * x[f + 1];
                        }
                    }
                }
                self.row[f] = if acc > 0.0 { acc } else { acc.exp_m1() };
            }
            for k in 0..n / 2 {
                self.out[o * n / 2 + k] = self.row[2 * k].max(self.row[2 * k + 1]);
            }
        }
        self.past.swap(0, 1);
        self.past[1].copy_from_slice(x);
    }
}

pub struct Model {
    convs: [Conv; 3],
    hidden: usize,
    w_ih: Vec<f32>,
    w_hh: Vec<f32>,
    b_ih: Vec<f32>,
    b_hh: Vec<f32>,
    h: Vec<f32>,
    gi: Vec<f32>,
    gh: Vec<f32>,
    head_w: Vec<f32>,
    head_b: Vec<f32>,
    /// Per head: the peak threshold validation tuned, and the frames between peaks.
    pub thresholds: [f32; HEADS],
    pub gaps: [u32; HEADS],
    input: Vec<f32>,
    prev_mel: Vec<f32>,
}

impl Model {
    /// The embedded weights. Panics only if `beat.bin` doesn't match this
    /// code's layer set, which the parity test catches.
    pub fn new() -> Self {
        parse(WEIGHTS).expect("model/beat.bin doesn't match model.rs's layers")
    }

    /// One frame's log-mel bands in, each head's probability out.
    pub fn step(&mut self, log_mel: &[f32]) -> [f32; HEADS] {
        let bands = self.prev_mel.len();
        debug_assert_eq!(log_mel.len(), bands, "a frame is {bands} bands");
        for (b, &m) in log_mel.iter().enumerate().take(bands) {
            // One huge sample makes a band infinite: kept, it would make the
            // conv history and the GRU state NaN, and every frame after it.
            let m = if m.is_finite() { m } else { 0.0 };
            self.input[b] = m;
            self.input[bands + b] = (m - self.prev_mel[b]).max(0.0);
            self.prev_mel[b] = m;
        }
        let [a, b, c] = &mut self.convs;
        a.step(&self.input);
        b.step(&a.out);
        c.step(&b.out);
        let (x, hd) = (&c.out, self.hidden);
        matvec(&self.w_ih, &self.b_ih, x, &mut self.gi);
        matvec(&self.w_hh, &self.b_hh, &self.h, &mut self.gh);
        for j in 0..hd {
            let r = sigmoid(self.gi[j] + self.gh[j]);
            let z = sigmoid(self.gi[hd + j] + self.gh[hd + j]);
            let n = (self.gi[2 * hd + j] + r * self.gh[2 * hd + j]).tanh();
            self.h[j] = (1.0 - z) * n + z * self.h[j];
        }
        let mut out = [0.0; HEADS];
        for (k, o) in out.iter_mut().enumerate() {
            let w = &self.head_w[k * hd..][..hd];
            *o = sigmoid(self.head_b[k] + w.iter().zip(&self.h).map(|(w, h)| w * h).sum::<f32>());
        }
        out
    }
}

impl Default for Model {
    fn default() -> Self {
        Self::new()
    }
}

fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

/// `out = w · x + b`, `w` row-major (out.len() × x.len()).
fn matvec(w: &[f32], b: &[f32], x: &[f32], out: &mut [f32]) {
    for (r, o) in out.iter_mut().enumerate() {
        *o = b[r]
            + w[r * x.len()..][..x.len()]
                .iter()
                .zip(x)
                .map(|(w, x)| w * x)
                .sum::<f32>();
    }
}

/// `beat.bin`'s layout is in rustjay-audio-model's `export.py`.
fn parse(bytes: &[u8]) -> Option<Model> {
    let mut at = 0;
    let mut take = |n: usize| -> Option<&[u8]> {
        let s = bytes.get(at..at + n)?;
        at += n;
        Some(s)
    };
    let u32s = |s: &[u8]| -> Vec<u32> {
        s.as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect()
    };
    let f32s = |s: &[u8]| -> Vec<f32> {
        s.as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect()
    };
    if take(4)? != b"RJBM" {
        return None;
    }
    let head = u32s(take(7 * 4)?);
    let [1, bands, c1, c2, c3, hidden, heads] = head[..]
        .try_into()
        .ok()
        .map(|h: [u32; 7]| h.map(|v| v as usize))?
    else {
        return None;
    };
    // Bounded, so no size below can overflow.
    let sane = |v: usize| (1..=4096).contains(&v);
    if heads != HEADS || bands % 8 != 0 || ![bands, c1, c2, c3, hidden].into_iter().all(sane) {
        return None;
    }
    let thresholds = f32s(take(HEADS * 4)?).try_into().ok()?;
    let gaps = u32s(take(HEADS * 4)?).try_into().ok()?;
    let mut conv = |c_in: usize, c_out: usize, bands: usize| -> Option<Conv> {
        Some(Conv {
            c_in,
            c_out,
            bands,
            w: f32s(take(c_out * c_in * 9 * 4)?),
            b: f32s(take(c_out * 4)?),
            past: [vec![0.0; c_in * bands], vec![0.0; c_in * bands]],
            row: vec![0.0; bands],
            out: vec![0.0; c_out * bands / 2],
        })
    };
    let convs = [
        conv(2, c1, bands)?,
        conv(c1, c2, bands / 2)?,
        conv(c2, c3, bands / 4)?,
    ];
    let (gates, x) = (3 * hidden, c3 * bands / 8);
    let model = Model {
        convs,
        hidden,
        w_ih: f32s(take(gates * x * 4)?),
        w_hh: f32s(take(gates * hidden * 4)?),
        b_ih: f32s(take(gates * 4)?),
        b_hh: f32s(take(gates * 4)?),
        h: vec![0.0; hidden],
        gi: vec![0.0; gates],
        gh: vec![0.0; gates],
        head_w: f32s(take(HEADS * hidden * 4)?),
        head_b: f32s(take(HEADS * 4)?),
        thresholds,
        gaps,
        input: vec![0.0; 2 * bands],
        prev_mel: vec![0.0; bands],
    };
    (at == bytes.len()).then_some(model)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `golden.bin` (from `export.py`): 400 frames of a CC0 eval render's
    /// log-mel bands, and PyTorch's heads on them.
    fn golden() -> (Vec<Vec<f32>>, Vec<[f32; HEADS]>) {
        let g = include_bytes!("../model/golden.bin");
        let word = |i: usize| u32::from_le_bytes(g[i * 4..i * 4 + 4].try_into().unwrap()) as usize;
        let (frames, bands, heads) = (word(0), word(1), word(2));
        assert_eq!((bands, heads), (80, HEADS));
        let f = |i: usize| f32::from_le_bytes(g[12 + i * 4..16 + i * 4].try_into().unwrap());
        let mels = (0..frames)
            .map(|t| (0..bands).map(|b| f(t * bands + b)).collect())
            .collect();
        let outs = (0..frames)
            .map(|t| std::array::from_fn(|k| f(frames * bands + t * heads + k)))
            .collect();
        (mels, outs)
    }

    /// The Rust forward pass against PyTorch's: the unfolded model, so the
    /// BatchNorm folding is checked too.
    #[test]
    fn matches_pytorch() {
        let (mels, outs) = golden();
        let mut m = Model::new();
        let mut worst = 0.0f32;
        for (mel, want) in mels.iter().zip(&outs) {
            for (got, want) in m.step(mel).iter().zip(want) {
                worst = worst.max((got - want).abs());
            }
        }
        assert!(worst < 1e-4, "max |rust - pytorch| = {worst}");
    }

    /// After infinite, NaN and saturating frames the model comes back: on
    /// the golden frames it ends as a fresh model does. Finite alone would
    /// pass a state stuck at a finite value (#365).
    #[test]
    fn a_non_finite_frame_doesnt_stick() {
        let (mels, _) = golden();
        let run = |m: &mut Model| mels.iter().map(|mel| m.step(mel)).collect::<Vec<_>>();
        let fresh = run(&mut Model::new());
        let mut m = Model::new();
        for bad in [
            1.0,
            f32::INFINITY,
            f32::NAN,
            f32::MAX.ln_1p(),
            f32::NEG_INFINITY,
        ] {
            m.step(&[bad; 80]);
        }
        let after = run(&mut m);
        assert!(after.iter().flatten().all(|p| p.is_finite()));
        // The second half: the conv history and the GRU have forgotten them.
        let worst = (mels.len() / 2..mels.len())
            .flat_map(|t| (0..HEADS).map(move |k| (t, k)))
            .map(|(t, k)| (after[t][k] - fresh[t][k]).abs())
            .fold(0.0f32, f32::max);
        assert!(worst < 1e-2, "max |after - fresh| = {worst}");
    }

    #[test]
    fn rejects_a_mismatched_file() {
        assert!(parse(WEIGHTS).is_some());
        assert!(parse(&WEIGHTS[..WEIGHTS.len() - 4]).is_none(), "short");
        let mut longer = WEIGHTS.to_vec();
        longer.extend([0; 4]);
        assert!(parse(&longer).is_none(), "long");
    }
}
