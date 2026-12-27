# Audio ML — tempo, beat, downbeat and per-instrument activations

Status: **planned 2026-12-22** (grilled). **M0 in progress** on `feat/audio-tracker`:
the DSP core, tracker, analysis thread and `AudioState` wiring are built and
tested; `eval.rs` waits for M1's renders. Inspired by VJ Lab's
[BeatSage](https://vjlab.ai/docs/beatsage/) (tempo/beat/downbeat → Link/OSC) and
[AudioSlice](https://vjlab.ai/docs/audioslice/what-is-audioslice) (per-instrument
signals from a small CPU network), and by krotala (`../krotala`, a friend's C++
tool: flux → autocorrelation tempo → CBSS phase → bar tracking).

**krotala is GPL-3 and this repo is MIT: take its ideas, never its code.** Every
algorithm here is reimplemented from the published papers.

## Why

`rustjay-audio` today:

- one FFT per 4096 samples, no overlap: ~11 analyses/s, too coarse to time a transient;
- the beat is the sum of the 8 *smoothed* dB bands over 1.3× its average: a level
  test, volume-dependent, not an onset;
- `beat_phase` is `(beat_counter + energy_ratio) * 0.1 % 1`, i.e. meaningless, which
  is why `stable_beat_phase()` returns 0 for audio;
- audio never estimates a tempo: `audio.bpm` is tap only (`rustjay-core/src/tap.rs`);
- all analysis runs inside the cpal callback.

## Decisions

| # | Decision | Why |
|---|---|---|
| 1 | Library first: rebuild `rustjay-audio`; a standalone BeatSage-style app (Link publish, OSC/MIDI send) comes later as a thin shell | Every app gets it; the crate is already on crates.io |
| 2 | ML, not bands, for instrument signals | User call |
| 3 | An **activation** model (per-frame probabilities), not source separation | Causal, a few ms per frame; separation is seconds of latency for stems nobody hears |
| 4 | Train our own on Slakh2100 (CC BY 4.0) + our own renders; BeatNet (CC-BY-4.0) as a baseline only | madmom and ADTOF weights are CC BY-NC-SA: unusable in an MIT crate |
| 5 | Hand-written Rust forward pass, no runtime crate | ~150k params; zero deps, zero alloc, explicit streaming state; `ort` brings a native lib, `tract` allocates per run |
| 6 | A classic tracker that doesn't care where its activation comes from; DSP flux is the fallback activation | Same tracker for ML and DSP (Pi 2, A/B); tap/×2/resync act on one state |
| 7 | cpal callback only pushes to a `crossbeam::ArrayQueue`; an analysis thread does the rest; a `Mutex<Snapshot>` publishes; events are counters | No compute on the OS audio thread; 94 Hz events seen by a 60 Hz reader without loss |
| 8 | New signals reach shows through `AudioTrigger.source` (a stem's onset; the steady clock's beat; the audio tracker's downbeat while it's the clock), a new `ModulationSource::AudioStem`, and `stable_beat_phase()` (decided 2026-12-24; a preset using `AudioStem` doesn't load on releases before it) | Smallest change to the existing modulation surface |
| 9 | Eval on renders with exact labels + a few real tracks by eye | A beatgrid is approximate; notes are exact |
| 10 | Renders train **and** eval, with a strict hold-out | Targets the Slakh dance-music gap without grading our own homework |
| 11 | A 21–32 ms window (1024 samples at 44.1 and 48 kHz, scaled to the rate and up to a power of two elsewhere: #363), 100 fps at any rate, mel bank built per rate, no resampler; `visual_latency_ms` shifts predictions only | ~15 ms onset latency instead of ~30 ms; a fixed 1024 was 5 ms at 192 kHz, shorter than a kick's cycle |
| 12 | Heads and layers as in [Model](#model) | Fixes the Rust layer vocabulary before training |
| 13 | New repo `rustjay-audio-model`; the engine gets two artefacts | Keeps Python and 150 GB out of engine CI |
| 14 | M0 (DSP core) ships alone, before ML | Fixes today's detector and sets the baseline |
| 15 | Through a breakdown the grid flywheels ≤ 16 bars; onsets fire only on real hits | Drops land on the grid; a silent kick is the honest signal |
| 16 | Full UI in egui only; actions are engine commands | KOVVBOJ is egui; commands are MIDI-learnable |
| 17 | Drums: Bitwig factory kits train, 2 CC0 kits eval; transit built-in synths only | Reproducible headless renders; eval set publishable |
| 18 | Port kovvboj's gates v2 process rules first, as their own PR | M0 is the first PR held to them |
| 19 | An eval ratchet gate, from M2 on | Once there are scores, they may only rise |

## Architecture

```
cpal callback ── downmix → ArrayQueue<f32> (~1 s; full = drop + count) ──▶ analysis thread
  core (pure, &[f32] in, no threads, no cpal):
    frames: 21–32 ms Hann (1024 at 44.1/48 kHz), hop = sr/100
    → features: 80 log-mel (bank built for the device rate) + positive diff
    → activation: Model (default once it wins) | Flux (DSP)
    → tracker: ACF tempo + harmonic histogram → CBSS phase → bar/downbeat → lock/flywheel
  ── Mutex<Snapshot> (held for a copy) ──▶ render thread → EngineState.audio, ModulationEngine
fft[8] / spectrum: their own larger window, unchanged (shaders, GUI, AudioBand)
```

Snapshot, per analysis frame:

- per source (Kick, Snare, Hats, Bass, Other, Mix): `level` 0–1, `onsets: u32`;
- grid: `bpm`, `confidence` 0–1, `locked`, `phase` + the `Instant` it was true at
  (readers project to now), `beat_in_bar`, `beats: u32`, `downbeats: u32`;
- `dropped_samples: u32`.

Mix onset and level are DSP (flux, RMS). "Is music" is tracker confidence plus a
silence gate. Neither is a model head.

## Tracker

- **Tempo:** autocorrelation of the beat activation over ~6 s, voted into a
  histogram that folds ×2, ÷2, ×1.5, ×⅔, ×¾, ×4⁄3 onto the held tempo. 60–200 BPM.
- **Phase:** cumulative beat-strength score (Davies & Plumbley 2007; Stark's online
  form), projected one period ahead to predict the next beat.
- **Bar:** downbeat activation picks which grid beat is the 1, with hysteresis.
  4/4 only in v1 (`beats_per_bar` stays configurable).
- **Lock:** auto-lock after sustained confidence; re-lock only on a sustained,
  clearly different tempo (a new song).
- **Breakdown:** the grid flywheels at the held tempo with decaying confidence for
  ≤ 16 bars, then stops (BPM 0, counters freeze). True silence stops it at once.
  Tap or a manual lock keeps it running indefinitely.
- **Overrides:** Tap (through the shared `AudioState::tap`), Tap-1, ×2, ÷2,
  Resync, Lock, each an engine command.
- **Latency:** `visual_latency_ms` (default 0) shifts beat/downbeat/phase earlier.
  Onsets react and can't be shifted; the UI says so.

## Model

- **Input:** 80 log-mel bands + their positive frame-to-frame difference.
- **Layers:** 3 causal conv2d blocks (3×3, causal in time; 16 → 32 → 32 ch;
  BatchNorm folded at export; ELU; max-pool over frequency only) → GRU(96,
  unidirectional) → linear + sigmoid heads. ~150k params, ~2 M MAC/frame, f32,
  no quantisation.
- **Heads:**

| Head | Slakh target | Render target |
|---|---|---|
| Onset: kick / snare+clap / hats / bass | MIDI note-ons (GM 35-36 / 37-40 / 42-46 / bass track) | `.dawproject` notes |
| Level: kick / snare / hats / bass / other | stem loudness − mix loudness (dB → 0–1) | same, from `bounce_stems` |
| Beat / downbeat | MIDI tempo map | bar and beat starts |

Levels relative to the mix are volume-independent by construction.

- **Weights:** `crates/rustjay-audio/model/beat.bin` (~600 KB: a small header with
  layer sizes + little-endian f32), embedded with `include_bytes!`. Changing sizes
  needs no Rust change; changing the layer set does.
- **Parity:** `golden.bin` holds PyTorch input/output vectors; a `cargo test`
  asserts the Rust forward pass matches.
- **Credits:** Slakh2100 (CC BY 4.0) in `model/README.md`, beside the weights.

## Data and eval

Repo `rustjay-audio-model` (Python training, render glue, labels, export). Data
lives on an external drive, never in git. Log-mel features are cached once so
training doesn't stream FLAC.

**Renders:** `outline.py` (`~/Documents/Bitwig Studio/outline`) song `.toml` →
`.dawproject` (notes, tempo, markers, no instruments) → `transit-cli`
(`../transit`, headless): a Sampler kit on the drum tracks (`mix.sampler_load_kit`),
built-in synths (`macro_oscillator`, `texture_synth`, `modal_voice`) on the rest,
a randomised `compressor` / `multiband_dynamics` master, sidechain where transit
can route it → mix + stems. Labels come straight from the notes.

| Set | Kits | Arrangements | Use |
|---|---|---|---|
| Train | Bitwig factory (48 full kit folders under `installed-packages`) | `outline.py --random` seeds, 110–175 BPM | training, with Slakh |
| Eval | 2 CC0 kits (freesound), never in training | dolla-, knife-, proggy-, crawdady-inspired, bass-grooves; fixed seeds | regression numbers; **published** with labels |
| Real | — | a few released tracks you play out | tempo vs published BPM, beat by eye |

`crates/rustjay-audio/examples/eval.rs` drives the pure core over WAV + label JSON.

| Measure | Metric | Target |
|---|---|---|
| Tempo | Acc1 (±4 %), Acc2 (octave errors allowed), seconds to lock | Acc2 ≥ 95 %, lock < 4 s |
| Beat | predicted-beat error, median and p95 (ms); continuity | median < ±15 ms |
| Downbeat | F-measure | ≥ 80 % on 4/4 |
| Kick/snare/hat onsets | F1 per class, Slakh test split | beat the DSP band-flux baseline |
| Baselines | DSP flux tracker, BeatNet, same files | ML must beat both to become default |

## Engine integration

- `AudioState` grows the snapshot fields; existing fields keep their meaning
  (`beat` = "the beat counter moved since last frame"). API/WS fields are additive.
- `SyncSource::Audio` follows the tracker; the Show Clock vocabulary in
  `CONTEXT.md` applies (the tracker is one tempo source for it).
- `stable_beat_phase()` returns the audio phase once confidence ≥ 0.6.
- `AudioTrigger` gains `#[serde(default)] source: Option<…>`: `Onset(Kick|Snare|Hats|Bass|Mix)`,
  `Beat`, `Downbeat`. When set, a counter step opens the gate for `hold`. Old presets
  load unchanged. **This is a saved-file change: it needs adversarial review.**
- New `ModulationSource::AudioStem { stem, gain, attack, smoothing }`.
- egui Audio tab: BPM with confidence colour, beat wheel with bar dots, Lock / Tap /
  Tap-1 / ×2 / ÷2 / Resync, ML/DSP switch, stem meters with onset lamps,
  `visual_latency_ms`. The trigger editor (`egui_tabs/modulation.rs`) gets a source
  picker. imgui only reads the tracker.

## Milestones

| | Where | Scope | Done when |
|---|---|---|---|
| G | engine | gates v2: kovvboj's process rules (bug-fix evidence, review brief, agent conduct, PR template) plus [kovvboj's amendments](#gates-v2-amendments) | merged |
| M0 | engine | pure core, DSP flux, tracker, analysis thread, snapshot, counters, `eval.rs`, wired into `EngineState` | tracker self-checks pass on in-Rust synthesised kick patterns (known BPM, tempo change, dropout); adversarial review of the callback/queue/thread; DSP baseline numbers once M1's first renders exist |
| M1 | model repo | spike: build `transit-cli`, render one template, check K117 → render pipeline, eval set, Slakh labels and features, training, export | eval set published; a model beats DSP on the renders |
| M2 | engine | forward pass, golden parity test, ML/DSP switch, `cargo xtask beat-eval` (published eval set fetched by pinned hash; scores may only rise, like the file-size ratchet) | eval table in the PR; ML is default only if it beats DSP and BeatNet and survives the real-music check |
| M3 | engine | modulation surface, egui UI, engine commands, guide pages | review of the `AudioTrigger` serde change; guide updated |
| later | — | standalone strip app: Link publish, OSC/MIDI send | — |

## Gates v2 amendments

From the kovvboj session (2026-12-22), after using the v2 rules on kovvboj
#58/#59/#61/#65 and engine #324/#325. kovvboj `main`'s AGENTS.md, CONTRIBUTING.md
and PR template are the current text. Port them with these changes:

- **Pre-existing findings:** a defect the change doesn't touch or claim becomes an
  issue, even if it meets the blocking bar.
- **New APIs:** when the fix adds an API, "seen failing first" can't compile. A
  negative control that restores the old behaviour behind the new signature
  counts. A control that still passes is reported as such.
- **Opt-in GPU tests:** `RUSTJAY_GPU_TESTS=1` tests never run in CI. The PR says
  they were run locally and pastes the output. (Running them on lavapipe in CI is
  a good separate PR.)
- **Engine APIs built for a host:** the reviewer gets the host's use as authority
  (e.g. kovvboj's `prepare` for #325).
- **Non-required jobs that never start** (macOS runner starved): merge on the
  required checks plus a local run of that OS's gates, noted on the PR.
- **Review triggers:** add real-time audio paths (the cpal callback and anything it
  calls, lock-free queues), and sizes from an external sender (network/IPC frame or
  buffer sizes) that become GPU resources.
- **Worktrees:** one `CARGO_TARGET_DIR` per worktree, and check the
  `gates: root` line, because xtask bakes in `CARGO_MANIFEST_DIR` (a shared target
  dir once gave a false "8 gates passed" for the other checkout).
- Skip `ui-literals`, `reachability` and `maintainer`; `rust-gates.yml` doesn't change.

## M0 as built (2026-12-22)

Decisions that came out of building it, each forced by a failing test in
`crates/rustjay-audio/tests/beat.rs`:

- **Tempo and phase listen to different things.** Tempo autocorrelates the
  whole mix's flux plus half the kick's, scaled by the kick weight below,
  centred, and only while the kick band plays. In the mix alone a kick and an
  off-beat hat are one eighth-note pulse, so 150–160 BPM four-on-the-floor
  read as 100 or 80 (third adversarial review); all of the kick let a
  syncopated bassline set the tempo (149 for 112). Beats are placed by the band that carries them, and only
  by its above-average activity (`max(0, x/mean − 1)`): the kick in
  four-on-the-floor (with mix flux in the phase, a breakdown's off-beat hats
  dragged the grid half a beat in 8 bars), the mix when the low end is busy
  off the beat. Which one: the band whose onsets fold onto one phase of the
  beat, weighed only while the kick band plays, so a breakdown keeps it.
- **Tried on real music (BlackHole, 11 min, two tracks).** Kick-only phase
  and mix+kick tempo put beats in the troughs of a 113 BPM track with no
  four-on-the-floor kick, and halved its confidence (0.45 vs 0.9). No ground
  truth, so the score was beats-on-onsets (mix flux at the beat over flux
  anywhere): 1.35 → 1.95. `examples/listen.rs` replays a live input or a raw
  recording. A wrong tempo locked across the gap between two tracks for ~13 s
  in both versions, until confidence became the comb's score (below).
- **The flywheel is fractional.** The phase score works in whole frames, so
  with no beat activity it rounded 47.6 frames to 48 every beat: +4 ms per
  beat, +136 ms by the drop. With no kick activity for two periods, the next
  beat lands exactly one (fractional) period on.
- **"Supported" means an onset on the beat while the music is periodic**
  (confidence ≥ 0.2). Stationary noise fires random onsets; periodicity is
  what it lacks. Noise still reaches 0.2 on ~6% of beats, so the grid stops
  when 64 of its last 72 beats were unsupported, not after 64 in a row (which
  one chance onset resets).
- **Confidence is the tempo comb's score at the tempo** (the autocorrelation
  over the beat's first four multiples), less the current run of unsupported
  beats. The autocorrelation at one beat counted claps on 2 and 4 against
  the beat: steady four-on-the-floor sat on the 0.6 LFO-snap line (0.55–0.67)
  once the kick left the tempo input; the comb reads ~0.77, noise less, and
  the gap between two tracks no longer locks a wrong tempo. Below 0.6,
  `stable_beat_phase()` is `NaN`, not 0.0: 0.7 then 0.0 read as a wrap and
  reset LFOs mid-beat at every dip (the second adversarial review).
- **The metrical level is the beat band's, at the kick rate (60–200 BPM,
  the user's call).** The comb with a prior at 120 confuses a tempo with ×½,
  ×⅔, ×1.5 and ×2 of it: 2:3 locks at 150–197 BPM, double time at 60–77,
  half time at 165–200 (rounds 3 and 4 of the review, each fix moving the
  error to another pattern). So after the comb picks, the related tempos are
  weighed by the band that carries the beat (the kick in four-on-the-floor:
  fully periodic at its rate, half at a beat and a half or half a beat), and
  the fastest that band repeats at nearly as well as any (0.9) is the tempo.
  If that band isn't regular (comb < 0.5, a busy bassline) the tempo input
  decides instead. `every_tempo_from_60_to_200_on_every_pattern` sweeps 198
  cases as a ratchet: two no-kick cases fail today and are listed.
- **No gate on the kick: the DSP can't tell a sure grid from a wrong one on
  breakbeats.** Review round 5 found breakbeat-family grooves (DnB two-step,
  boom bap, breaks) confidently wrong, and LFOs snapping off the beat. A gate
  on how regularly the kick repeats rejected them, and real house with them:
  on a real house track tracked perfectly (120.0 BPM, 112 of 119 beats on the
  kick) the kick band repeats 0.07–0.32 a beat on and contrasts 2.7 at the
  grid's beats, while the synthetic breaks read ~0.5 and 3.3–5 (no bassline,
  no reverb). The user chose to ship without it: the breakbeat grooves, the
  busy no-kick bassline and a hats-only intro after a pause are ratchets in
  `tests/beat.rs` (#344, #345); round 6 widened the class to 12/8 and 3/4
  grooves whose kick doesn't mark every beat. The tracker keeps the `pulse` input (the kick
  while it plays) for the level correction. Real recordings: house 97% of
  beats at ≥ 0.6, a 142 BPM track 86% (but its beats-on-onsets is 0.89, an
  open question), the rest as before.
- **Five seconds of silence clears the tempo history; shorter silence holds
  it, and the estimate.** Kept across a pause, the last track's tempo came
  back and an intro's first (off-beat) hat started the grid; cleared at every
  stop (0.5 s), a one-bar silence drop had no grid for 4.5 s after the drop.
  The estimate needs 4.5 s (four periods at 60 BPM), so a cold start doesn't
  flip to half tempo.
- **A stopped grid starts from now.** Restarting from its last beat before
  the stop fired every missed beat at once (192 beats in 16 bars after a
  minute's pause; the adversarial review found it).
- **The bar's accent is low-end energy, not flux,** and only on supported
  beats, as a running mean per position. Flux barely sees a bass note under
  the kick (the 1 read ~10% over the other beats); energy sees it ~20% over,
  and the 1.1 margin is set to that. The M0 accent test had passed on the
  start-up's luck.
- **Volume independence comes from two places:** the per-activation running
  mean and the log-mel compression. Either alone kept beat timing identical at
  −40 dB, so the volume test also compares kick-onset counts, which an
  absolute onset threshold breaks.
- **`AudioState.bpm` keeps the last tempo when the grid stops**, so
  tempo-synced LFOs carry on; `tempo_confidence` reading 0 is the "stopped"
  signal. `stable_beat_phase()` uses the audio phase at confidence ≥ 0.6.
- Beat events land ~10–20 ms after the kick on the synthetic patterns (the
  causal window). Calibrate that against M1's renders; `visual_latency_ms`
  (M3) covers the rest.
- `AudioState` moved to `rustjay-core/src/audio_state.rs`, because `state.rs`
  passed its file-size row.

## After M0

- **A tap locks the beat and the phase, and lets go when the music drifts**
  (#334, the user's call). The tapped grid runs one period on from the tap,
  through silence too; while it does, the music's own beat (the score's peak
  within half a beat) is checked against it, and off by an eighth of a beat on
  six of the last eight beats ends the lock. A lock by hand (`Lock(true)`)
  never lets go by itself.

## M2, first slice (2026-12-24)

- **What's built:**
  - `src/model.rs`, the forward pass. It matches PyTorch to 6.6e-7 on `model/golden.bin` (r3c's: 4.5e-7).
  - `Activation::{Flux, Model}` on `Analysis`, with **Flux the default**.
  - `listen --file … --ml`.
- **The model is run r4 of rustjay-audio-model.** It has no level heads yet, so levels stay the bands'.
- **The model's outputs reach the tracker over their running means,** with a floor of 0.05, the same units as the flux. The beat head sets the tempo and the phase, and the kick head is the pulse.
- **Two inputs stay DSP:**
  - The bar's accent stays the low end's: with r3c's downbeat head, eval renders' downbeat F was 0.11 (not re-measured for r4).
  - The clear hits that start a grid stay the DSP's: the kick and snare heads fire on steady white noise.
- **Not yet built:** `beat-eval` in CI (it waits for the eval set to be published).
- **M3's first slice:** the egui Audio tab's tracker controls (Lock, ×2, ÷2, Sync, 1) as `AudioCommand`s, and the Beat model switch (`AudioState::model`, saved as `audio_model`, off by default). LOCK is lit only for a hand lock (`Grid::hand_locked`, `AudioState::tempo_hand_locked`): the tracker's own hold ends in a long silence.
- **M3's second slice:** the tab's Beat & Sources section: a beat wheel and bar dots from the grid, and a meter per source with a lamp lit by its onsets.
- **M3's third slice:** decision 8 in the Modulation tab: a trigger's **Fires on** (band energy, a stem's onset, Beat, Downbeat) and a **Stem** source.
- **The Onset model switch (after M3):** the source onsets take the model apart from the tracker (`Analysis::set_onset_model`, `AudioState::onset_model`, saved as `audio_onset_model`, off by default, though a config from before it loads it as its `audio_model` was, since that switched the onsets too; the GLES2 path keeps it off). The model loads while either reads it, about 2% of an M-series core. Against the eval renders' kick stems (−20/+60 ms), Kick onsets scored F1 0.531 (precision 0.368) on the band and 0.822 (0.715) on the model's head; snare against clap 0.337 → 0.465 (recall 0.88 → 0.50); hats 0.799 → 0.850. Most of the band's false Kick onsets were bass and synth notes in 0–150 Hz. The eval renders come from the training generator, so those numbers don't carry to real music. On a 2 h BlackHole capture of a house set (local only; reference = the tracker's sure beats, 9,497 of them), Kick recall 0.835 → 0.675 and on-beat share 0.317 → 0.672 (F 0.46 → 0.67, the model better in 11 of 12 ten-minute chunks); on four earlier non-house captures the Kick head barely fired (30 onsets against the band's 393 on one), and at −40 dB its recall is 0.10. Hence off by default at first. **Then on by default (new settings; old ones keep their choice):** the owner, testing vp404, found the band stem triggers erratic on hip hop and house and the model's not; on that hip hop track (~102 BPM, 60 s captured locally) the band's Kick onsets fell evenly on every 16th (23/27/23/27%, 6.5 a second: bass ripple), the model's 1.4 a second, 92% on eighth-note positions. Labelled real-music kicks are still the missing check. A SuperFlux kick band (#386, closed) fixed synthetic cut kicks but lost on-beat kicks on real captures.
- **M3's fourth slice:** the tracker's buttons as edge-triggered parameters (`TRACKER_BUTTONS`: `audio/tempo_lock`, `tempo_double`, `tempo_half`, `resync`, `downbeat_now`, `tap`) for MIDI learn, OSC and the web remote, whose Modulation panel gets the buttons and a confidence-coloured BPM.
- **Through the tracker, against the DSP:**

| | DSP | r3c | r4 |
|---|---|---|---|
| Eval renders, beat F | 0.773 | 0.695 | **0.911** |
| Eval renders, downbeat F | 0.357 | 0.302 | **0.396** |
| Slakh test, beat F | **0.763** | 0.734 | 0.726 |
| Slakh test, downbeat F | **0.478** | 0.467 | 0.459 |
| Slakh test, 4/4 one-tempo tracks, beat F | 0.777 | **0.792** | 0.777 |
| BlackHole real music, beats on onsets | 1.60 | **1.97** | 1.89 |
| Onset F, Slakh test: kick | 0.28 | **0.76** | **0.76** |
| Onset F, Slakh test: snare+clap | 0.34 | **0.66** | 0.64 |
| Onset F, Slakh test: hats | 0.68 | **0.73** | **0.73** |
| Onset F, eval renders: kick | 0.52 | 0.73 | **0.86** |

- **r3c lost on the CR78 eval kit.** It heard the off-beat bass as kicks there, so its beat landed on the "and" (F 0 on two renders). r4 trained at levels up to +18 dB (mastered music runs ~13 dB over Slakh's −20 dBFS) and on 120 more renders, whose drums come from Bitwig's Drum Machines plus its Classic Drum Machines (none named as a CR-78): it locks those two at 0.97 and 0.99. One CR78 render got worse: knife-inspired-cr78, 0.54 → 0.33 (the DSP: 0.15). The weakness was found on the eval set, so r4's eval numbers are optimistic; on validation the two runs tie (0.659 vs r3c's 0.664).
- **On the synthetic tests (`RUSTJAY_AUDIO_ML=1 cargo test --test beat`) 21 of 24 pass** (r3c: 18). The 3 failures:
  - the tempo sweep: 25 of its 198 cases fail (r3c: 26), and it also counts the 10 known DSP failures that now pass.
    - Full and kick + hats at 60, and kick + hats at 70, are sure of the "and".
    - 22 no-kick tempos from 105 to 187.5 BPM land off the beat (r3c: 16), 127.5 and 132.5 at half tempo.
    - r3c's kick patterns at 160, 187.5 and 200 BPM (halved, or unsure) pass;
  - the breakdown drop lands 220 ms early;
  - the groove ratchet: DnB two-steps, boom bap, breakbeat and waltzes the DSP fails now pass, which the ratchet counts as a failure; 12/8 at 66 and 80 is off the beat.
- **A synthetic bassline on 16ths over the kick locked r3c at half tempo (64 for 128); r4 holds 128.**

## `cargo xtask beat-eval DIR`

The tracker on the eval set, with each activation, against floors that only
rise (`xtask/src/beat_eval.rs`). It isn't in `gates` yet: the set isn't
published, so CI can't fetch it. Run it on any change to `rustjay-audio`'s
analysis or the model's weights, and paste the rows it prints in the pull
request. The run takes about 8 s.

- **The set:** each eval render's mix as a mono 16-bit WAV, with its
  `labels.json`, each file pinned by its blake3 hash. It's on the data drive in
  `rustjay-audio-model/evalset/`, written by the command in that repo's README.
- **Mono is (L+R)/2.** That's 3 dB under the f32 files the tables above were
  measured on: ffmpeg mixes to float at (L+R)·0.707. The DSP is level-sensitive
  (#353), so its scores here differ a little from the tables'. The model's
  don't.
- **The scores:** per render, beat F, downbeat F and kick, snare and hats
  onset F, scored as rustjay-audio-model's `score.py` scores them. All 20 rows
  were checked against the Python scorers.
- **A floor moves only with its scores:**
  - A score under its floor fails, and so does one over it, until its row is
    raised to match.
  - Lowering a row is a decision; the pull request says why.
- **Means at the start (faf7b38, r4):**

| | Beat F | Downbeat F | Kick F | Snare F | Hats F |
|---|---|---|---|---|---|
| DSP | 0.802 | 0.324 | 0.532 | **0.333** | 0.696 |
| Model | **0.936** | **0.407** | **0.864** | 0.299 | **0.744** |

- **knife-inspired was re-rendered at seed 8 (2026-12-24).**
  - **Why:** seed 3's bass was noise, not a note: FM with the timbre at 91, a
    median spectral flatness of 0.57 (white noise is 1). It was the loudest
    track, 12 dB over the CR78 kick.
  - **How the seed was chosen:** on the stems alone, before any scoring, as
    the first from 6 whose synth stems all have a flatness under 0.3. Seeds 6
    and 7 failed on a noisy Pulse.
  - **Which numbers use which render:** the tables above and the means just
    above used seed 3.
- **The means with seed 8:**

| | Beat F | Downbeat F | Kick F | Snare F | Hats F |
|---|---|---|---|---|---|
| DSP | 0.881 | **0.440** | 0.566 | **0.341** | 0.747 |
| Model | **0.944** | 0.381 | **0.841** | 0.331 | **0.802** |

## The BeatNet baseline (2026-12-24)

- **What ran:** BeatNet (M. Heydari, F. Cwitkowitz and Z. Duan, ISMIR 2021;
  <https://github.com/mjhydri/BeatNet>, CC BY 4.0), pip release 1.1.3, in a
  scratch venv. It isn't a dependency.
- **Online mode** is causal (a particle filter), as ours is.
- **Offline mode** (madmom's DBN) looks ahead, so it's a ceiling rather than a
  rival.
- **Model 1** is the best of BeatNet's three on the eval set (online beat F
  0.762, against 0.594 and 0.301); picking it only favours the baseline.

| | Eval set, beat F | Eval set, downbeat F | Slakh test, beat F | Slakh test, downbeat F | BlackHole, beats on onsets |
|---|---|---|---|---|---|
| DSP | 0.802 | 0.324 | 0.763 | 0.478 | 1.60 |
| Model (r4) | **0.936** | **0.407** | 0.726 | 0.459 | **1.89** |
| BeatNet online | 0.762 | 0.362 | **0.787** | **0.545** | 1.81 |
| BeatNet offline (ceiling) | 0.883 | 0.509 | 0.840 | 0.646 | 1.83 |

- **Inputs:**
  - The eval set is `beat-eval`'s WAVs.
  - Slakh and BlackHole are the same files as the engine's rows above.
- **BlackHole alignment:** BeatNet's beats are shifted to the engine's mean
  latency on the eval set: +18 ms online, +24 ms offline. Shifted 12 to 18 ms
  either side, online scores 1.65.
- **Slakh test by kind of track** (beat F / downbeat F):

| | Tracks | DSP | Model (r4) | BeatNet online | BeatNet offline |
|---|---|---|---|---|---|
| 4/4, one tempo, drums | 81 | 0.777 / 0.487 | 0.777 / 0.477 | 0.776 / 0.523 | 0.833 / 0.628 |
| Tempo changes | 54 | 0.740 / 0.464 | 0.657 / 0.439 | 0.793 / 0.559 | 0.843 / 0.668 |
| Other meters | 10 | 0.784 / 0.475 | 0.677 / 0.471 | 0.873 / 0.653 | 0.916 / 0.721 |
| No drums | 6 | 0.740 / 0.492 | 0.748 / 0.378 | 0.746 / 0.516 | 0.782 / 0.565 |

- **The model beats both** on the eval set and on BlackHole, and **loses to
  both** on Slakh. On 4/4, one-tempo tracks with drums, the three causal
  trackers tie on beat F; the model loses on tempo changes and other meters.
- **BeatNet's downbeats are better than ours on every kind of Slakh track.**
- **So the model stays off by default.** M2's rule is to beat the DSP and
  BeatNet.
- **What it points at:**
  - With the model, the tracker follows tempo changes and other meters worse
    than with the flux.
  - The bar's accent is weaker than BeatNet's joint beat and downbeat filter.

## The metrical level (2026-12-24, parked)

Most of the model's Slakh gap is octave errors, not lost beats.

- **How often each tracker picks the labelled level** (of the 151 Slakh test
  tracks):

  | | Labelled tempo | Double |
  |---|---|---|
  | DSP | 67% | 20% |
  | Model | 61% | 25% |
  | BeatNet online | 83% | 8% |

- **Which songs get doubled:** those labelled about 74 BPM, which our trackers
  read at about 146. 48% of Slakh test is labelled under 100 BPM.
- **Why:** the tracker takes the fastest level its pulse (the kick) repeats at,
  by the decision that tempo is the kick rate. Slow pop with eighth-note kicks
  reads double.
- **The beat head as the pulse, in Model mode:**
  - It lifted Slakh beat F from 0.726 to 0.777, and the 4/4 one-tempo tracks
    from 0.777 to 0.819.
  - But it halved knife-inspired-basic01, a 130 BPM track, to 65 (beat F
    0.986 → 0.556).
  - On synthetic slow grooves with eighth-note kicks it got the level right on
    17 of 24, against 13 with the kick.
- **A guard didn't help:** letting the beat activation halve the kick's level
  only when it repeats 1.5× better at half changed nothing (Slakh 0.726).
- **The beat head doesn't know the level.** On Slakh validation, its comb at
  half the kick's level over the comb at the level itself has a median of 1.009
  on the 69 tracks that should halve and 1.003 on the 152 that shouldn't. The
  beat pulse gives 1.018 against 1.007. No margin separates the two groups: the
  best one that halves no dev render fixes 14 tracks and breaks 11.
- **Tempo separates them, not the model.** Halving whenever the half is still
  70 BPM or more (a kick level of 140 or more) fixes 46 of the 69 and breaks 12
  of the 152, with no dev render halved. But it's a tempo rule, and it reads
  drum and bass at 174 as 87.
- **Parked:** tempo stays the kick rate. Slakh's slow songs reading double is
  a known gap between its labels' convention and ours. A learned level needs a
  training target for the beat period.

## Open

- Needs the external drive, 2 CC0 kits, and the transit K117 spike.
- Vocals, pan and pitch per source are out of v1 (no usable dataset with vocals).
