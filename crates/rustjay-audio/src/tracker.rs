//! The beat tracker: an onset activation in, tempo, beat phase and bar out.
//!
//! - **Tempo:** autocorrelation of the activation over ~5 s, each candidate
//!   period scored by a comb over its first four multiples, weighted by a
//!   tempo prior and smoothed over time.
//! - **Phase:** the cumulative beat-strength score of Davies & Plumbley (2007),
//!   in the online form of Stark, Davies & Plumbley (2009): halfway through a
//!   beat the score is projected one period ahead to predict the next beat.
//! - **Bar:** the beat that carries the most accent, bar after bar, is the 1.
//!
//! Written from those papers. krotala (GPL) was the inspiration, never a source.

/// Analysis frames per second.
pub const FPS: f32 = 100.0;

/// Frames of history: ~5 s, enough for four periods at 60 BPM... nearly.
const HIST: usize = 512;
const BPM_MIN: f32 = 60.0;
const BPM_MAX: f32 = 200.0;
const BPM_STEP: f32 = 0.5;
const BINS: usize = 281; // (BPM_MAX - BPM_MIN) / BPM_STEP + 1
/// Four periods at 60 BPM.
const MAX_LAG: usize = 400;
/// History needed before the first tempo estimate: four periods at 60 BPM
/// fit, so no tempo is judged on fewer multiples than another (3 s flipped
/// between a tempo and its half for a second).
const MIN_FRAMES: usize = 450;
const ESTIMATE_EVERY: u32 = 10;
/// Tempos the comb mistakes for each other, as ratios to the estimate.
const RELATED: [f32; 7] = [1.0 / 3.0, 0.5, 2.0 / 3.0, 1.0, 1.5, 2.0, 3.0];
/// A faster level is the beat if the beat band repeats this well there.
const LEVEL_MARGIN: f32 = 0.9;
/// The beat band picks the level only if it repeats at least this well.
const REGULAR: f32 = 0.5;
/// How much of the tempo histogram survives each estimate.
const HIST_KEEP: f32 = 0.85;

/// Confidence below which the tempo isn't followed (a breakdown keeps what it had).
const FOLLOW_CONF: f32 = 0.2;
/// A stopped grid starts again only after this many clear hits in the last
/// ~5 s: steady noise, hum and pure tones make the tempo comb score, but no
/// clear hits. (A buzzing drone makes them: #358.)
const START_HITS: f32 = 4.0;
/// How much of the onset count survives a frame: ~5 s.
const HITS_KEEP: f32 = 1.0 - 1.0 / 500.0;
/// The activation is in units of its running mean (or of the onset floor,
/// when quieter), so a history that varies less than this per frame is flat:
/// a steady tone's frame-to-frame ripple, not music.
const FLAT: f32 = 1e-3;
/// Confidence held for `LOCK_FRAMES` that locks the tempo.
const LOCK_CONF: f32 = 0.5;
const LOCK_FRAMES: u64 = 250;
/// A held tempo moves to a new one only after it disagrees for this long.
const RELOCK_FRAMES: u64 = 600;
/// Tempos within this ratio, after folding musical ratios, agree.
const AGREE: f32 = 0.03;
const FOLDS: [f32; 7] = [1.0, 2.0, 0.5, 1.5, 2.0 / 3.0, 0.75, 4.0 / 3.0];

/// Cumulative score memory: how much the past outweighs the new onset.
const ALPHA: f32 = 0.9;
/// Tightness of the transition window around one period back.
const ETA: f32 = 5.0;

/// Frames after a beat before its support and accent are judged (onsets peak late).
const CHECK_DELAY: u64 = 4;
/// Unsupported beats the grid runs on before it stops: 16 bars of 4/4...
const FLYWHEEL_BEATS: u32 = 64;
/// ...of its last this many, so the odd chance onset in noise can't hold it up.
const SUPPORT_WINDOW: u32 = 72;
/// Silent frames that stop the grid at once: 0.5 s.
const SILENCE_FRAMES: u32 = 50;
/// Silent frames that end a track: its tempo history goes. 5 s, longer than
/// a silence drop of a bar or two.
const PAUSE_FRAMES: u32 = 500;

const BEATS_PER_BAR: u8 = 4;
/// Supported beats a new grid places before it reports being sure (its
/// confidence stays under `STABLE_CONFIDENCE`; 0 would read as stopped): its
/// phase starts from "now" and settles onto the onsets over its first beats,
/// so an LFO snapping to the first ones landed 38–140 ms off (#347).
const START_BEATS: u32 = 4;
const ACCENT_KEEP: f32 = 0.85;
const ALIGN_MARGIN: f32 = 1.1;
const ALIGN_BARS: u32 = 4;
/// Bars a new grid's first alignment needs: it has no 1 of its own to keep
/// yet, and four bars put the downbeat on it 13 s into the music (#346).
const ALIGN_BARS_FIRST: u32 = 2;

/// A user override, applied on the analysis thread.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Command {
    /// A tap marks a beat; with a tempo (once there are enough taps) it also
    /// locks the grid's tempo and phase to the taps, through silence too, until
    /// the music drifts from it (a sloppy tap, the wrong tempo) or `Lock(false)`.
    /// `frame` is the analysis frame the tap fell on, fractional and possibly
    /// ahead of the latest one analysed; `None` is now.
    Tap {
        tempo: Option<f32>,
        frame: Option<f64>,
    },
    /// The beat is now.
    Resync,
    /// Double the tempo.
    Double,
    /// Halve the tempo.
    Half,
    /// Hold the current tempo (`true`) or follow the music again (`false`).
    Lock(bool),
    /// The nearest beat is the 1.
    DownbeatNow,
}

/// The beat grid at one analysis frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Grid {
    /// Beats per minute; 0 when no grid is running.
    pub bpm: f32,
    /// 0–1: how periodic the music is at this tempo, decaying while the grid
    /// runs on unsupported. 1 while the tempo is held by hand.
    pub confidence: f32,
    /// The tempo is held, not following the music: by hand, or by the
    /// tracker once it's sure (which a long silence still stops).
    pub locked: bool,
    /// Held by hand (`Lock(true)`, or a tapped tempo): through silence too,
    /// until `Lock(false)` or the music drifts from it.
    pub hand_locked: bool,
    /// 0–1 through the current beat.
    pub phase: f32,
    /// 0 on the 1.
    pub beat_in_bar: u8,
    /// Every beat counts one; compare with the last value seen.
    pub beats: u32,
    /// Every downbeat counts one.
    pub downbeats: u32,
}

struct Ring {
    buf: Vec<f32>,
    head: usize,
    len: usize,
}

impl Ring {
    fn new() -> Self {
        Self {
            buf: vec![0.0; HIST],
            head: 0,
            len: 0,
        }
    }
    fn push(&mut self, x: f32) {
        self.head = (self.head + 1) % HIST;
        self.buf[self.head] = x;
        self.len = (self.len + 1).min(HIST);
    }
    /// The value `ago` frames back; 0 is the newest.
    fn ago(&self, ago: usize) -> f32 {
        if ago >= self.len {
            0.0
        } else {
            self.buf[(self.head + HIST - ago) % HIST]
        }
    }

    fn clear(&mut self) {
        self.len = 0;
    }
}

pub(crate) struct Tracker {
    act: Ring,
    /// `pulse`'s history: a kick, when it's regular, is the beat.
    pulse: Ring,
    accent: Ring,
    score: Ring,
    frame: u64,
    since_estimate: u32,
    last_onset: u64,
    /// The last frame with beat activity to follow.
    last_beat_act: u64,
    quiet_frames: u32,
    /// A leaky count of clear hits: ~how many in the last 5 s.
    hits: f32,
    // Scratch, sized once.
    work: Vec<f32>,
    acf: Vec<f32>,
    pulse_acf: Vec<f32>,
    obs: Vec<f32>,
    hist: Vec<f32>,
    future: Vec<f32>,
    weights: Vec<f32>,
    weights_tau: f32,
    // Tempo.
    est_bpm: f32,
    conf: f32,
    held: Option<f32>,
    manual: bool,
    /// The held tempo's octave came from ×2 / ÷2: the music can't undo it.
    octave_by_hand: bool,
    /// The lock came from a tap: it lets go when the music drifts from it.
    tapped: bool,
    /// The last eight beats of a tapped lock, newest in bit 0: 1 where the
    /// music's beat was off the tapped one.
    drift: u8,
    lock_since: Option<u64>,
    relock_since: Option<u64>,
    /// Beat period in frames; 0 = no grid.
    tau: f32,
    // Phase, in fractional frames: a flywheel at a tempo that isn't a whole
    // number of frames per beat mustn't round every beat the same way.
    last_beat: f64,
    next_beat: Option<f64>,
    check_at: Option<u64>,
    beats: u32,
    /// Each recent beat, newest in bit 0: 1 if supported. A fresh grid starts
    /// with every beat supported, so it gets its whole flywheel.
    support: u128,
    // Bar.
    accents: [f32; BEATS_PER_BAR as usize],
    beat_in_bar: u8,
    challenger: (usize, u32),
    /// The bar has held or moved since the grid started: later moves need
    /// `ALIGN_BARS`, the first `ALIGN_BARS_FIRST`.
    aligned: bool,
    /// Supported beats since the grid last started, to `START_BEATS`.
    placed: u32,
    downbeats: u32,
}

impl Tracker {
    pub(crate) fn new() -> Self {
        Self {
            act: Ring::new(),
            pulse: Ring::new(),
            accent: Ring::new(),
            score: Ring::new(),
            frame: 0,
            since_estimate: 0,
            last_onset: 0,
            last_beat_act: 0,
            quiet_frames: 0,
            hits: 0.0,
            work: vec![0.0; HIST],
            acf: vec![0.0; MAX_LAG + 1],
            pulse_acf: vec![0.0; MAX_LAG + 1],
            obs: vec![0.0; BINS],
            hist: vec![0.0; BINS],
            future: vec![0.0; HIST],
            weights: vec![0.0; HIST],
            weights_tau: 0.0,
            est_bpm: 0.0,
            conf: 0.0,
            held: None,
            manual: false,
            octave_by_hand: false,
            tapped: false,
            drift: 0,
            lock_since: None,
            relock_since: None,
            tau: 0.0,
            last_beat: 0.0,
            next_beat: None,
            check_at: None,
            beats: 0,
            support: u128::MAX,
            accents: [0.0; BEATS_PER_BAR as usize],
            beat_in_bar: BEATS_PER_BAR - 1,
            challenger: (0, 0),
            aligned: false,
            placed: 0,
            downbeats: 0,
        }
    }

    /// One analysis frame. `act` (volume-independent) sets the tempo;
    /// `beat_act` places the beats, and should be the part of the music that
    /// marks them (the kick, for dance music), so a breakdown's off-beat hats
    /// can't drag the phase. `pulse` is what marks the beat when it repeats
    /// every beat (the kick while it plays, else 0): regular, it sets the
    /// metrical level, and it's the only thing the grid is sure of.
    /// `accent` marks a downbeat; `onset` says whether anything hit, `hit`
    /// whether it hit clearly (as steady noise rarely does); `silent` whether
    /// the input is.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn step(
        &mut self,
        act: f32,
        beat_act: f32,
        pulse: f32,
        accent: f32,
        onset: bool,
        hit: bool,
        silent: bool,
    ) {
        self.frame += 1;
        self.hits = self.hits * HITS_KEEP + if hit { 1.0 } else { 0.0 };
        self.quiet_frames = if silent { self.quiet_frames + 1 } else { 0 };
        // Silence long enough to stop the grid isn't part of the tempo: as
        // zeros it steps the history, which the autocorrelation reads as a
        // period (200 BPM after the music stopped, half time after a gap).
        // Shorter gaps, between the hits, are.
        if self.quiet_frames <= SILENCE_FRAMES {
            self.act.push(act);
            self.pulse.push(pulse);
        }
        // A pause, not a silence drop: the next music starts over. Kept across
        // a pause, the last track's history brought its tempo back and started
        // the grid on an intro's first (off-beat) hit; cleared at every stop,
        // a one-bar silence drop had no grid for 4.5 s after it.
        if self.quiet_frames == PAUSE_FRAMES {
            self.act.clear();
            self.pulse.clear();
            self.hits = 0.0;
            // The last track's bar out-voted the next track's 1 for bars (#346).
            self.accents = [0.0; BEATS_PER_BAR as usize];
            self.challenger = (0, 0);
        }
        self.accent.push(accent);
        if onset {
            self.last_onset = self.frame;
        }
        if beat_act > 1.0 {
            self.last_beat_act = self.frame;
        }
        if self.quiet_frames > SILENCE_FRAMES && !self.manual {
            self.stop();
        }
        self.since_estimate += 1;
        // Not in silence: the window would end in it (200 BPM kept after the
        // music stopped). The estimate holds for Lock, Double and Half.
        if self.since_estimate >= ESTIMATE_EVERY && self.quiet_frames == 0 {
            self.since_estimate = 0;
            self.estimate();
            self.follow_tempo();
        }
        self.step_phase(beat_act);
        if self.check_at == Some(self.frame) {
            self.check_beat();
        }
    }

    pub(crate) fn grid(&self) -> Grid {
        if self.tau <= 0.0 {
            return Grid {
                beat_in_bar: self.beat_in_bar,
                beats: self.beats,
                downbeats: self.downbeats,
                ..Grid::default()
            };
        }
        let span = self
            .next_beat
            .map_or(self.tau as f64, |nb| (nb - self.last_beat).max(1.0));
        let confidence = if self.manual {
            1.0
        } else if self.placed < START_BEATS {
            self.conf.min(rustjay_core::STABLE_CONFIDENCE / 2.0)
        } else {
            // The current run of unsupported beats, not the window's count:
            // the first beat a drop supports brings the confidence back.
            let run = self.support.trailing_zeros().min(FLYWHEEL_BEATS);
            // ponytail: nothing here can tell a confident grid on the "and"
            // of a breakbeat from a right one. A gate on the kick's regularity
            // that rejected synthetic breaks rejected real house too (its
            // bassline shares the kick band). M2's learned beat activation.
            self.conf * (1.0 - run as f32 / FLYWHEEL_BEATS as f32)
        };
        Grid {
            bpm: 60.0 * FPS / self.tau,
            confidence: confidence.clamp(0.0, 1.0),
            locked: self.held.is_some(),
            hand_locked: self.manual,
            phase: ((self.frame as f64 - self.last_beat) / span).clamp(0.0, 0.999) as f32,
            beat_in_bar: self.beat_in_bar,
            beats: self.beats,
            downbeats: self.downbeats,
        }
    }

    pub(crate) fn command(&mut self, cmd: Command) {
        let bpm = if self.tau > 0.0 {
            60.0 * FPS / self.tau
        } else {
            self.est_bpm
        };
        match cmd {
            Command::Tap { tempo, frame } => {
                let fresh = self.tau <= 0.0;
                if let Some(t) = tempo.filter(|t| t.is_finite() && *t > 0.0) {
                    self.manual = true;
                    self.tapped = true;
                    self.drift = 0;
                    self.held = Some(t);
                    self.set_tau(t);
                }
                // A tap more than 2 s off the analysis says nothing about the
                // beat now (`read_grid` drops older ones); take it as now.
                let now = self.frame as f64;
                let near = |f: &f64| (f - now).abs() <= 2.0 * FPS as f64;
                let at = frame.filter(near).unwrap_or(now);
                if fresh && self.tau > 0.0 {
                    // The grid this tap starts has counted no beat: its start
                    // point isn't one, and the tap's is the last (#383).
                    self.seed(self.fold(at));
                } else {
                    self.resync_at(at);
                }
            }
            Command::Resync => self.resync_at(self.frame as f64),
            Command::Double | Command::Half if bpm > 0.0 => {
                let t = if cmd == Command::Double {
                    bpm * 2.0
                } else {
                    bpm / 2.0
                };
                if (BPM_MIN / 2.0..=BPM_MAX * 2.0).contains(&t) {
                    self.octave_by_hand = true;
                    self.held = Some(t);
                    self.set_tau(t);
                }
            }
            Command::Lock(true) if bpm > 0.0 => {
                self.manual = true;
                self.tapped = false;
                self.held = Some(bpm);
                self.set_tau(bpm);
            }
            Command::Lock(false) => {
                self.manual = false;
                self.tapped = false;
                self.held = None;
                self.lock_since = None;
                self.relock_since = None;
            }
            Command::DownbeatNow => {
                let past_half = self.grid().phase >= 0.5;
                // The next beat steps beat_in_bar on, so "the next beat is the 1"
                // means the last position now.
                self.beat_in_bar = if past_half { BEATS_PER_BAR - 1 } else { 0 };
                self.accents = [0.0; BEATS_PER_BAR as usize];
                self.challenger = (0, 0);
                // The hand set the 1: later moves need the full ALIGN_BARS.
                self.aligned = true;
            }
            Command::Double | Command::Half | Command::Lock(true) => {}
        }
    }

    fn stop(&mut self) {
        self.tau = 0.0;
        self.placed = 0;
        self.aligned = false;
        self.held = None;
        self.conf = 0.0;
        self.next_beat = None;
        self.check_at = None;
        self.support = u128::MAX;
        self.lock_since = None;
        self.relock_since = None;
        self.hist.fill(0.0);
    }

    /// A beat at frame `at`: the score's history is replaced by a grid through
    /// it, so the next predictions follow it rather than the old phase. On a
    /// tempo, `at` folds by whole beats to the grid beat nearest the last one
    /// counted (#337). Within half a beat of it, the tap moves that beat, to
    /// just ahead of the analysis if it was read before its audio, and fires
    /// none; further on, it's a beat not counted yet, counted now. So a tap
    /// never fires a beat twice, skips one, or bursts to catch up.
    fn resync_at(&mut self, at: f64) {
        let now = self.frame as f64;
        let tau = self.tau as f64;
        if tau <= 0.0 {
            self.last_beat = at.min(now);
            self.next_beat = None;
            return;
        }
        let mut beat = self.fold(at);
        if (beat + tau - self.last_beat).abs() < tau / 2.0 {
            beat += tau;
        } else if beat - self.last_beat >= tau / 2.0 {
            self.beat(beat);
        }
        self.seed(beat);
    }

    /// The grid beat at or before now on `at`'s phase. Needs a tempo.
    fn fold(&self, at: f64) -> f64 {
        let now = self.frame as f64;
        at - ((at - now) / self.tau as f64).ceil() * self.tau as f64
    }

    /// The last beat is `beat`, perhaps just ahead of now, and the score's
    /// history a grid through it. Needs a tempo.
    fn seed(&mut self, beat: f64) {
        let (now, tau) = (self.frame as f64, self.tau as f64);
        self.last_beat = beat;
        self.next_beat = None;
        let period = tau.round().max(1.0) as usize;
        // The last grid beat at or before now.
        let past = if beat > now { beat - tau } else { beat };
        let since = (now - past).round().max(0.0) as usize;
        for ago in 0..HIST {
            let i = (self.score.head + HIST - ago) % HIST;
            let on = ago >= since && (ago - since).is_multiple_of(period);
            self.score.buf[i] = if on { 1.0 } else { 0.0 };
        }
        self.score.len = HIST;
    }

    fn estimate(&mut self) {
        let n = self.act.len;
        if n < MIN_FRAMES {
            return;
        }
        if !autocorrelate(&self.act, &mut self.work, &mut self.acf) {
            self.conf *= 0.7;
            return;
        }
        let pulse_ok = autocorrelate(&self.pulse, &mut self.work, &mut self.pulse_acf);
        // A kick lands within a frame of its period: each lag takes the peak
        // within a frame either side, or a tempo whose period isn't whole
        // frames loses to a slower multiple that is (180 read as 60).
        let mut prev = self.pulse_acf[0];
        for l in 0..MAX_LAG {
            let here = self.pulse_acf[l];
            self.pulse_acf[l] = prev.max(here).max(self.pulse_acf[l + 1]);
            prev = here;
        }
        let max_lag = MAX_LAG.min(n - 1);
        // How periodic at this lag: the autocorrelation over its first four
        // multiples, so a clap on 2 and 4 counts for the beat, not against it.
        let comb = |acf: &[f32], lag: f32| {
            let ls = (1..=4)
                .map(|k| lag * k as f32)
                .take_while(|l| *l <= max_lag as f32);
            let (s, n) = ls.fold((0.0, 0), |(s, n), l| (s + lerp(acf, l), n + 1));
            (s / n.max(1) as f32).max(0.0)
        };
        let mut best = 0.0f32;
        for b in 0..BINS {
            let bpm = BPM_MIN + b as f32 * BPM_STEP;
            let o = comb(&self.acf, 60.0 * FPS / bpm) * prior(bpm);
            self.obs[b] = o;
            best = best.max(o);
        }
        if best <= 0.0 {
            self.conf *= 0.7;
            return;
        }
        for (h, o) in self.hist.iter_mut().zip(&self.obs) {
            *h = *h * HIST_KEEP + o / best * (1.0 - HIST_KEEP);
        }
        let bi = argmax(&self.hist);
        // Parabolic interpolation between bins.
        let offset = if bi > 0 && bi + 1 < BINS {
            let (a, b, c) = (self.hist[bi - 1], self.hist[bi], self.hist[bi + 1]);
            let d = a - 2.0 * b + c;
            if d < 0.0 { 0.5 * (a - c) / d } else { 0.0 }
        } else {
            0.0
        };
        self.est_bpm = BPM_MIN + (bi as f32 + offset) * BPM_STEP;
        // The metrical level, by the band that carries the beat (the kick, in
        // four-on-the-floor): of the tempos the comb mistakes for this one,
        // the fastest at which that band repeats nearly as well as at any. A
        // kick every beat repeats at its own rate, but only half as well a
        // beat and a half on (2:3) or half a beat on (double time), and the
        // prior alone halves 174.
        let in_range = |b: f32| (BPM_MIN * 0.99..=BPM_MAX * 1.01).contains(&b);
        let related = RELATED.map(|r| self.est_bpm * r);
        let top = |acf: &[f32]| {
            related
                .iter()
                .filter(|b| in_range(**b))
                .map(|b| comb(acf, 60.0 * FPS / b))
                .fold(0.0, f32::max)
        };
        // Only by a regular pulse (a kick): onsets in general carry eighths,
        // and the fastest level they repeat at is double time (boom bap and
        // a waltz at 90 read 180). Otherwise the prior's pick.
        if pulse_ok && top(&self.pulse_acf) >= REGULAR {
            let best = top(&self.pulse_acf);
            let level = related
                .iter()
                .filter(|b| {
                    in_range(**b) && comb(&self.pulse_acf, 60.0 * FPS / **b) >= LEVEL_MARGIN * best
                })
                .fold(0.0f32, |a, b| a.max(*b));
            if level > 0.0 {
                self.est_bpm = level.min(BPM_MAX);
            }
        }
        let raw = comb(&self.acf, 60.0 * FPS / self.est_bpm).min(1.0);
        self.conf = self.conf * 0.7 + raw * 0.3;
    }

    fn follow_tempo(&mut self) {
        if self.manual {
            return;
        }
        if self.conf < FOLLOW_CONF
            || (self.tau <= 0.0 && self.hits < START_HITS)
            || self.quiet_frames > SILENCE_FRAMES
            || self.est_bpm <= 0.0
        {
            // Nothing better than what we have: hold it.
            self.lock_since = None;
            self.relock_since = None;
            return;
        }
        let (est, now) = (self.est_bpm, self.frame);
        match self.held {
            Some(h) => {
                let (folded, ratio) = fold(est, h);
                // Twice the tracker's own hold is a disagreement: a half-time
                // intro locks 63, and the drop's 126 folds onto it until the
                // next track (#387). Not half: a breakdown reads slow, and
                // would drag 120 to 60. Nor twice one halved by hand.
                let octave = ratio == 2.0 && !self.octave_by_hand;
                if (folded / h - 1.0).abs() < AGREE && !octave {
                    self.relock_since = None;
                    if ratio == 1.0 {
                        self.held = Some(h + (est - h) * 0.05);
                    }
                } else if self.conf >= LOCK_CONF {
                    let since = *self.relock_since.get_or_insert(now);
                    if now - since >= RELOCK_FRAMES {
                        self.octave_by_hand = false;
                        self.held = Some(est);
                        self.relock_since = None;
                    }
                } else {
                    self.relock_since = None;
                }
            }
            None if self.conf >= LOCK_CONF => {
                let since = *self.lock_since.get_or_insert(now);
                if now - since >= LOCK_FRAMES {
                    self.octave_by_hand = false;
                    self.held = Some(est);
                    self.lock_since = None;
                }
            }
            None => self.lock_since = None,
        }
        self.set_tau(self.held.unwrap_or(est));
    }

    fn set_tau(&mut self, bpm: f32) {
        if self.tau <= 0.0 {
            // A stopped grid starts again from now, not from its last beat
            // before it stopped: that one's long past, and every beat from
            // there to now would fire at once.
            self.last_beat = self.frame as f64;
            self.next_beat = None;
        }
        self.tau = 60.0 * FPS / bpm.clamp(BPM_MIN / 2.0, BPM_MAX * 2.0);
        if (self.tau - self.weights_tau).abs() > 0.25 {
            self.weights_tau = self.tau;
            for (d, w) in self.weights.iter_mut().enumerate().skip(1) {
                let x = ETA * (d as f32 / self.tau).ln();
                *w = (-0.5 * x * x).exp();
            }
        }
    }

    /// The transition window: from half a period to two periods back.
    fn window(&self) -> (usize, usize) {
        let lo = (self.tau * 0.5).round().max(1.0) as usize;
        let hi = ((self.tau * 2.0).round() as usize).min(HIST - 1);
        (lo, hi)
    }

    fn step_phase(&mut self, act: f32) {
        if self.tau <= 0.0 {
            self.score.push(act);
            return;
        }
        let (lo, hi) = self.window();
        // Not pushed yet, so the score `d` frames back is ago(d - 1).
        let phi = (lo..=hi)
            .map(|d| self.weights[d] * self.score.ago(d - 1))
            .fold(0.0, f32::max);
        self.score.push((1.0 - ALPHA) * act + ALPHA * phi);
        let now = self.frame as f64;
        match self.next_beat {
            None if now >= self.last_beat + self.tau as f64 * 0.5 => self.predict(),
            Some(nb) if now >= nb => self.beat(nb),
            _ => {}
        }
    }

    /// Project the score one period ahead with no new onsets and take the
    /// strongest frame near where a beat is expected. With no beat activity
    /// for two periods there's nothing to project, so the beat lands exactly
    /// one period on.
    /// A held tempo by hand or tap keeps its phase too: the beat lands one
    /// period on. A tap lets go once the music's own beat, where the score
    /// peaks, is off it by an eighth of a beat on six of the last eight
    /// beats (a sloppy tap, or the wrong tempo); a lock by hand never does.
    fn predict(&mut self) {
        let flywheel = self.last_beat + self.tau as f64;
        if self.frame.saturating_sub(self.last_beat_act) as f32 > 2.0 * self.tau {
            self.next_beat = Some(flywheel);
            return;
        }
        let (lo, hi) = self.window();
        let span = (self.tau.round() as usize).clamp(2, HIST);
        for i in 0..span {
            // Frame now + 1 + i; `d` back is in the past ring or in `future`.
            let phi = (lo..=hi)
                .map(|d| {
                    let v = if d > i {
                        self.score.ago(d - i - 1)
                    } else {
                        self.future[i - d]
                    };
                    self.weights[d] * v
                })
                .fold(0.0, f32::max);
            self.future[i] = ALPHA * phi;
        }
        let expect =
            (self.last_beat + self.tau as f64 - self.frame as f64).clamp(1.0, span as f64) as f32;
        let sigma = self.tau / 4.0;
        let weighted = |i: usize| {
            let z = (i as f32 + 1.0 - expect) / sigma;
            self.future[i] * (-0.5 * z * z).exp()
        };
        let best = (0..span)
            .max_by(|a, b| weighted(*a).total_cmp(&weighted(*b)))
            .unwrap_or(0);
        // Parabolic refinement to a fraction of a frame.
        let offset = if best > 0 && best + 1 < span {
            let (a, b, c) = (weighted(best - 1), weighted(best), weighted(best + 1));
            let d = a - 2.0 * b + c;
            if d < 0.0 {
                (0.5 * (a - c) / d).clamp(-0.5, 0.5)
            } else {
                0.0
            }
        } else {
            0.0
        };
        let music = self.frame as f64 + best as f64 + 1.0 + offset as f64;
        if self.manual && self.tapped {
            // The music's beat within half a beat of the tapped one, unweighted.
            let ahead = flywheel - self.frame as f64;
            let half = self.tau as f64 / 2.0;
            let peak = (0..span)
                .filter(|i| ((*i as f64 + 1.0) - ahead).abs() <= half)
                .max_by(|a, b| self.future[*a].total_cmp(&self.future[*b]));
            if let Some(peak) = peak {
                let off = ((peak as f64 + 1.0) - ahead).abs() > self.tau as f64 / 8.0;
                self.drift = self.drift << 1 | off as u8;
                if self.drift.count_ones() >= 6 {
                    self.manual = false;
                    self.tapped = false;
                    self.held = None;
                    self.lock_since = None;
                    self.relock_since = None;
                }
            }
        }
        self.next_beat = Some(if self.manual { flywheel } else { music });
    }

    /// The beat predicted for `at` (fractional frames) has arrived.
    fn beat(&mut self, at: f64) {
        self.last_beat = at;
        self.next_beat = None;
        self.beats = self.beats.wrapping_add(1);
        self.beat_in_bar = (self.beat_in_bar + 1) % BEATS_PER_BAR;
        if self.beat_in_bar == 0 {
            self.downbeats = self.downbeats.wrapping_add(1);
        }
        self.check_at = Some(self.frame + CHECK_DELAY);
    }

    /// Judge the last beat once its onset has had time to peak: did an onset
    /// land on it while the music was periodic (noise has onsets too), and how
    /// accented was it?
    fn check_beat(&mut self) {
        self.check_at = None;
        let accent = (0..=(2 * CHECK_DELAY) as usize)
            .map(|ago| self.accent.ago(ago))
            .fold(0.0, f32::max);
        let supported = self.last_onset + 2 * CHECK_DELAY >= self.frame && self.conf >= FOLLOW_CONF;
        self.support = self.support << 1 | supported as u128;
        self.placed = (self.placed + supported as u32).min(START_BEATS);
        if self.unsupported() > FLYWHEEL_BEATS && !self.manual {
            self.stop();
            return;
        }
        let pos = self.beat_in_bar as usize;
        // A beat with no onset on it says nothing about which beat is the 1
        // (a grid finding its phase sits between the hits).
        if supported {
            // A running mean per position, from its first beat: one that
            // started a beat late mustn't trail for bars.
            let a = &mut self.accents[pos];
            *a = if *a == 0.0 {
                accent
            } else {
                *a + (accent - *a) * (1.0 - ACCENT_KEEP)
            };
        }
        if pos + 1 == BEATS_PER_BAR as usize {
            self.align_bar();
        }
    }

    fn unsupported(&self) -> u32 {
        SUPPORT_WINDOW - (self.support & ((1 << SUPPORT_WINDOW) - 1)).count_ones()
    }

    /// After a full bar: if another position has clearly out-accented the 1
    /// for several bars running, it becomes the 1.
    fn align_bar(&mut self) {
        let need = if self.aligned {
            ALIGN_BARS
        } else {
            ALIGN_BARS_FIRST
        };
        let best = argmax(&self.accents);
        if best == 0 || self.accents[best] <= self.accents[0] * ALIGN_MARGIN {
            // The 1 holds: counted as (0, bars) until it has held long enough,
            // but only bars it out-accents the rest in. A flat bar (an intro
            // with no bar accent) says nothing about where the 1 is (#382).
            let sure =
                (1..self.accents.len()).all(|i| self.accents[0] > self.accents[i] * ALIGN_MARGIN);
            let held = if self.challenger.0 == 0 {
                self.challenger.1 + sure as u32
            } else {
                sure as u32
            };
            self.aligned |= held >= need;
            self.challenger = (0, held);
            return;
        }
        self.challenger = if self.challenger.0 == best {
            (best, self.challenger.1 + 1)
        } else {
            (best, 1)
        };
        if self.challenger.1 >= need {
            let n = BEATS_PER_BAR as usize;
            self.accents.rotate_left(best);
            self.beat_in_bar = ((self.beat_in_bar as usize + n - best) % n) as u8;
            self.challenger = (0, 0);
            self.aligned = true;
        }
    }
}

/// A log-Gaussian tempo prior around 120 BPM: octave errors resolve toward
/// club tempos, and ×2 / ÷2 fix the rest by hand.
fn prior(bpm: f32) -> f32 {
    let x = (bpm / 120.0).log2() / 0.9;
    (-0.5 * x * x).exp()
}

/// The musical ratio that brings `est` closest to `held`, and the result.
fn fold(est: f32, held: f32) -> (f32, f32) {
    FOLDS
        .iter()
        .map(|&r| (est / r, r))
        .min_by(|a, b| (a.0 - held).abs().total_cmp(&(b.0 - held).abs()))
        .unwrap_or((est, 1.0))
}

/// The normalised autocorrelation of `ring`, oldest first and lightly
/// smoothed so a peak one frame off still lines up, into `acf`. False if the
/// history is flat: normalised, a steady tone's ripple reads as a tempo.
fn autocorrelate(ring: &Ring, work: &mut [f32], acf: &mut [f32]) -> bool {
    let n = ring.len;
    let w = &mut work[..n];
    for (i, x) in w.iter_mut().enumerate() {
        let ago = n - 1 - i;
        *x =
            0.25 * ring.ago(ago + 1) + 0.5 * ring.ago(ago) + 0.25 * ring.ago(ago.saturating_sub(1));
    }
    let mean = w.iter().sum::<f32>() / n.max(1) as f32;
    w.iter_mut().for_each(|x| *x -= mean);
    let e0: f32 = w.iter().map(|x| x * x).sum();
    if e0 <= FLAT * n as f32 {
        return false;
    }
    for (l, a) in acf.iter_mut().enumerate().take(n) {
        let s: f32 = w[..n - l].iter().zip(&w[l..]).map(|(a, b)| a * b).sum();
        *a = s / e0 * n as f32 / (n - l) as f32;
    }
    true
}

fn lerp(v: &[f32], x: f32) -> f32 {
    let i = x.floor() as usize;
    if i + 1 >= v.len() {
        return v.last().copied().unwrap_or(0.0);
    }
    let t = x - i as f32;
    v[i] * (1.0 - t) + v[i + 1] * t
}

fn argmax(v: &[f32]) -> usize {
    v.iter()
        .enumerate()
        .max_by(|a, b| a.1.total_cmp(b.1))
        .map_or(0, |(i, _)| i)
}
