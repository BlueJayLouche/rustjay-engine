# Audio ML — tempo, beat, downbeat and per-instrument activations

Status: **planned 2026-12-22** (grilled). **M0 merged** (#349; the tap lock
#350). **M1 started:** the render spike works and the first DSP baseline on
exact labels is in [M1 so far](#m1-so-far-2026-12-22). Inspired by VJ Lab's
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
| 8 | New signals reach shows through `AudioTrigger.source`, a new `AudioStem`, and `stable_beat_phase()` (**tentative**: revisit once outputs are real) | Smallest change to the existing modulation surface |
| 9 | Eval on renders with exact labels + a few real tracks by eye | A beatgrid is approximate; notes are exact |
| 10 | Renders train **and** eval, with a strict hold-out | Targets the Slakh dance-music gap without grading our own homework |
| 11 | 1024 window, 100 fps at any rate, mel bank built per rate, no resampler; `visual_latency_ms` shifts predictions only | ~15 ms onset latency instead of ~30 ms |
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
    frames: 1024 Hann, hop = sr/100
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
- **Credits:** Slakh2100 (CC BY 4.0) in the crate README and NOTICE.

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

## M1 so far (2026-12-22)

The repo `rustjay-audio-model` exists only on this machine for now. It holds
`render.py` (outline song → transit → mix, stems, labels) and `score.py` (the
`listen --file` CSV against the labels). Renders are on ColdStore under
`rustjay-audio-model/renders/`.

- **The K117 spike works.** transit opens outline's `.dawproject` with notes,
  tempo and markers, but every track arrives on `macro_oscillator`.
  `render.py` sets a sampler on each drum track and loads one Bitwig one-shot.
  outline puts every drum on note 36, which is a new kit's first pad. Other
  tracks get a random `macro_oscillator` patch; `render.py` also sets random
  volumes and adds a master track with a random compressor.
- **transit gotchas:**
  - the kit loader skips symlinks;
  - a failed kit load is a reply, not an error;
  - relative paths resolve against the session's folder;
  - a new track's id follows the import's ids.
- **Stems carry the track's fader and the master's processing**, so they're
  bounced with the master compressor bypassed.
- **Cost:** a 232 s song renders in 54 s and takes 230 MB of 24-bit FLAC.
- **The render is sample-accurate.** Every hit of a sample lands at the same
  offset from its note (spread 0.02 ms). An onset label is the note's time
  plus the sample's attack (first sample at a tenth of its peak, at the file's
  own rate). `render.py --check` asserts this on a synthetic kit, and fails
  with the clip offset, the attack or the tempo wrong.
- **First DSP baseline: tempo is solved, the beat isn't.** Over five outline
  templates and five kits, Acc1 is 1.0, except 0.87 on a broken-kick song.
  Beat F (±70 ms) runs 0.37–0.99. Matched beats run 15–20 ms late (the causal
  window).
  - **About 50 ms late:** in some mixes the grid sits at +65–85 ms by section.
    A hat 18.5 dB under the kick, on the off-beats, is enough; the kick alone
    tracks at +17 ms (#351). The real-house proxy couldn't see this: it
    measured beats against kick-band onsets.
  - **Off-beat lock:** the `kick:broken` sections of knife-inspired lock half
    a beat off (the #345 class).
- **The eval set exists:**
  - Two CC0 Freesound kits, listed by Freesound ID in the model repo's
    `eval-kits.csv`.
  - The five templates, each rendered with both kits, on ColdStore under
    `renders-eval/`.
  - DSP baseline (main): beat F 0.771.
- **#351 is held for M2 (the user's call).** Three DSP fixes were tried; each
  traded one class of music for another. The held-out eval set backed none of
  them clearly:
  - A level-relative compression made bright loud mixes late.
  - Lifting quiet input cost the CR78 kit.
  - A 200 Hz beat band doubled off-beat locks on a synthetic off-beat bass.

  The data is on #351, and the branch `fix/beat-late-on-hats` is kept. The
  reviews' other findings are #353–#356.

## Open

- Decision 8 is tentative.
- M1 next: training renders (Bitwig kits, random seeds and tempos) and Slakh.
- Vocals, pan and pitch per source are out of v1 (no usable dataset with vocals).
