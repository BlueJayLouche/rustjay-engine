# Audio Analysis

rustjay-engine captures audio from the system default input and analyses it every frame. The results are available in `EngineState::audio` from `build_uniforms()` and `prepare()`.

## The audio state

```rust
pub struct AudioState {
    pub volume:           f32,       // RMS loudness, normalised [0, 1]
    pub fft:              [f32; 8],  // 8-band spectrum, [0, 1] each
    pub beat:             bool,      // a beat fell since the last frame
    pub bpm:              f32,       // the beat tracker's tempo (or the tapped one)
    pub beat_phase:       f32,       // position within the current beat [0, 1)
    pub beats:            u32,       // beats so far: compare with the last value
    pub downbeats:        u32,       // downbeats so far
    pub beat_in_bar:      u8,        // 0 on the 1
    pub tempo_confidence: f32,       // 0–1; 0 when the grid has stopped
    pub tempo_locked:     bool,      // tempo held, not following the music
    pub source_levels:    [f32; 6],  // Kick, Snare, Hats, Bass, Other, Mix
    pub source_onsets:    [u32; 6],  // onsets so far, same order
    // ...
}
```

### Volume

`volume` tracks the RMS loudness of the current audio frame, normalised to `[0, 1]`. It responds quickly — useful for direct amplitude-reactive effects.

### FFT bands

`fft` splits the audio spectrum into 8 bands from bass to treble. Band 0 captures the lowest frequencies (sub-bass / kick drum energy), band 7 captures the highest (hi-hat / air).

```rust
let bass   = engine.audio.fft[0]; // kick, sub-bass
let mid    = engine.audio.fft[3]; // midrange, snare
let treble = engine.audio.fft[7]; // hi-hat, brightness
```

All band values are normalised to `[0, 1]`.

### The beat grid

A beat tracker finds the tempo, predicts where the next beat falls, and keeps a bar count. Its beat timing shifts a little with the input level ([#353](https://github.com/BlueJayLouche/rustjay-engine/issues/353)). Through a breakdown it keeps the grid running at the last tempo for up to 16 bars, so the drop lands on the beat. It stops at once on silence, unless a tapped tempo holds it (see Tap tempo below). A grid starts only after a few clear hits, so steady noise, mains hum or a pure tone rarely starts one; a buzzing drone, a loud sub-bass rumble, or hum just after the music still can ([#358](https://github.com/BlueJayLouche/rustjay-engine/issues/358)). In very dense or very quiet music the clear hits can take a while, and the grid starts late.

`beat` is `true` on the frame after a beat. Use it to trigger instantaneous events:

```rust
fn build_uniforms(&self, s: &MyState, engine: &EngineState) -> MyUniforms {
    let flash = if engine.audio.beat { 1.0_f32 } else { 0.0_f32 };
    // fade flash out in the shader using a time uniform
    MyUniforms { flash, .. }
}
```

`beat` fires on every beat the grid runs, at any confidence, including bars without the music: up to 16 through a breakdown, or after the music stops on a noisy input, and longer on hum or a drone. `tempo_confidence` falls over those bars. For beats you need the music to be playing, also check `tempo_confidence >= STABLE_CONFIDENCE` (0.6, the line tempo-synced LFOs snap at).

To catch every beat, even if you don't read the state every frame, keep the last `beats` you saw and compare. The same goes for `downbeats` and `source_onsets`.

`beat_phase` ramps from 0 to 1 across each beat, projected to the moment you read it, so it's smooth at any frame rate. `beat_in_bar` is 0 on the 1. `tempo_confidence` stays under 0.6 for a new grid's first few beats while its phase settles, falls while the grid runs on without the music, and reads 0 once the grid has stopped. `bpm` keeps the last tempo when the grid stops, so tempo-synced LFOs carry on.

```rust
let phase = engine.audio.beat_phase; // ramps 0→1 between beats
```

### Sources

`source_levels` and `source_onsets` cover Kick, Snare, Hats, Bass, Other and Mix, in that order. A source's level is its loudness relative to the whole mix (−30 dB reads 0, the whole mix reads 1), so it doesn't depend on volume. Mix's level is relative to its recent peak. The levels are frequency bands: Kick is below 150 Hz, Snare 1–4 kHz, Hats above 6 kHz, Bass below 250 Hz, and Other 250 Hz–6 kHz. With the Audio tab's **Onset model** on, the default, Kick, Snare, Hats and Bass onsets come from the learned model. A band also fires on everything else in its range: the Kick band on bass notes and 808s, the Snare band on vocals and synths. On two hours of house, 67% of the model's Kick onsets fell on the beat against the band's 32%, though it found fewer of the kicks (68% against 84%); on a hip hop track the band's Kick onsets fell evenly on every 16th, where the model's sat on the beat and the "and". It needs a healthy input level: on quiet input it misses kicks. With it off, Kick, Snare and Hats count onsets from their bands, and Bass counts none. Mix counts onsets from the whole signal either way, and Other never counts onsets. **Beat model** only chooses what the beat tracker reads. The Pi (GLES2) build keeps the onsets on the bands. A band's onsets include its fluctuations on steady noise, such as room tone between tracks ([#355](https://github.com/BlueJayLouche/rustjay-engine/issues/355)).

## Using audio in your effect

### Direct audio reactivity

Read FFT bands or volume directly in `build_uniforms()`:

```rust
fn build_uniforms(&self, s: &MyState, engine: &EngineState) -> MyUniforms {
    let bass = engine.audio.fft[0];
    MyUniforms {
        displacement: s.displacement_amount * bass,
        brightness:   0.5 + engine.audio.volume * 0.5,
        // ...
    }
}
```

### Stems and triggers in the Modulation tab

In **LFO MAP** mode (or KOVVBOJ's **MOD**), clicking a control offers them in one click: **+ Hit · Kick**, **Snare**, **Hats**, **Bass**, **Beat** or **Bar** make a Trigger that fires on each one and bind it, and **+ Level · *stem*** binds a stem's level.

- **+ Stem level** adds a source that follows one source's level, with attack, release and gain, like an audio band. A band mixes every instrument in its range; a stem is one instrument. It's a level, not hits: in a mix it rarely goes quiet, so on a pad's trigger it holds the pad down. For a press on every hit, use a **Trigger** with **Fires on** set to the stem.
- A **Trigger**'s **Fires on** picks what opens its gate for **Hold** seconds:
  - **Band energy:** the band's jump above its average, as before.
  - **A stem's onset:** Kick, Snare, Hats or Mix, and Bass with the Onset model on.
  - **Beat:** the steady clock that tempo-synced LFOs snap to. That's Link, ProDJ, or the audio tracker once it's sure; with no steady clock, nothing fires.
  - **Downbeat:** the audio tracker's 1, with the Audio sync source and once the tracker is sure of its tempo.

  Each hit is its own press: a hit while the gate is still open closes it for 40 ms and then opens it for the full **Hold**, so a pad or an envelope retriggers on every hit rather than holding one press. That hit lands 40 ms late; a hit on a closed gate is immediate. **Min gap** drops hits closer than it to the last; with the bands, about half a beat keeps the kick and drops the bass ripple after it.

  Set an ADSR's gate to the trigger for an envelope on every kick or every bar. **Fires on** can change after the trigger is assigned: its assignments stay, and it starts afresh on the new source.
- **Older releases:**
  - A preset with a Stem source doesn't load at all in a release from before this one (in KOVVBOJ, the whole set doesn't). Saving a preset of the same name there replaces it.
  - There, a trigger's **Fires on** is ignored, and it fires on its band.

### Via the routing matrix

For a more flexible setup — letting the user choose which FFT band drives which parameter at runtime — use the [Routing Matrix](routing.md). Routing contributions are already included when you call `engine.get_param()`.

## Tap tempo

The Audio tab has a tap-tempo button. The user can also tap `Shift+T` on the output window. Tap tempo overrides the audio BPM estimate but is itself overridden by Ableton Link or ProDJ Link if those sources are active.

With audio as the sync source, a tapped tempo locks the beat grid to your taps: its tempo and its phase, the beat landing where you tapped. It holds through silence, so taps alone drive the LFOs. It lets go by itself when the music drifts from it, a beat landing an eighth of a beat or more off the tapped one on six of eight beats (a sloppy tap, or the wrong tempo), and the beat tracker takes over again.

For tempo-reactive effects, always use `engine.effective_bpm()` rather than `engine.audio.bpm` — it accounts for whichever source is active. See [Tempo Sync](tempo-sync.md).
