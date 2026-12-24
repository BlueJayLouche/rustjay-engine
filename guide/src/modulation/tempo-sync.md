# Tempo Sync

rustjay-engine can lock to three external tempo sources. Enabling them is a feature-flag choice; selecting between them at runtime is a user choice from the Audio tab.

In [kovvboj](../examples/kovvboj.md) the tab row is replaced by the app's own shell — open **Audio** as a window from the View menu; the Sync section is folded into it.

## Sources

### Audio beat detection (always available)

The default. The engine analyses the audio input to estimate BPM and track beat phase.

Tap tempo is also available to set BPM manually:
- **Desktop:** `Shift+T` on the output window, or the tap button in the Audio tab
- **Headless / web:** **Tap** button in the Modulation panel — two taps give an immediate estimate; up to 8 taps refine the average. The BPM display updates after each tap.

The Audio tab's **Tempo & Sync** section steers the beat tracker when it gets the music wrong:
- The **BPM** turns green once the tracker is sure enough for LFOs to snap to its phase, and amber while it's still finding the beat. Hover over it to see the confidence.
- **LOCK** holds the current tempo, through breakdowns and silence too, until you click it again. It's lit only while you hold it, or after a tapped tempo. Once the tracker is sure of steady music it holds the tempo by itself, but a long silence ends that hold.
- **×2** and **÷2** move the tempo up or down an octave.
- **SYNC** puts the beat now.
- **1** makes the nearest beat the downbeat.
- With **MIDI MAP** on, clicking one of these buttons, or TAP, learns it to a pad or knob instead of pressing it. OSC and the web remote reach them too ([External Control](../external-control.md#the-beat-trackers-buttons)).
- **Beat model** tracks the beat with the learned model instead of the spectral flux. It's off by default, and the choice is saved with the app's settings. It doesn't change the per-source onsets: the **Onset model** switch under Beat & Sources does that ([Modulation](README.md)).
  - It's better on steady four-on-the-floor dance music, and worse on tempo changes and odd meters.
  - Both trackers read some slow songs at double tempo when their kick plays eighth notes, and the model does so a little more often. **÷2** fixes it.
  - Switch between songs. Switched mid-song, the grid can stay on the off-beat ([#369](https://github.com/BlueJayLouche/rustjay-engine/issues/369)); **SYNC** on a beat puts it back.

No features needed. Works offline. Quality depends on the audio signal.

### Ableton Link (`link` feature)

Joins the local Link session — synchronises BPM and beat phase with Live, Serato, Traktor, or any other Link-enabled app on the same network.

```toml
[dependencies]
rustjay-engine = { git = "...", features = ["link"] }
```

**Requires CMake** (`brew install cmake` / `apt install cmake`). Linking against Ableton Link makes the resulting binary **GPL-2.0+**.

When Link peers are present, the engine joins the session automatically once the user activates the Link source. The Sync tab shows the current peer count, beat phase bar, and quantum (loop length) slider.

### ProDJ Link (`prodj` feature)

Receives BPM, beat phase, and track metadata from Pioneer CDJ/XDJ/DJM gear on the same LAN.

```toml
[dependencies]
rustjay-engine = { git = "...", features = ["prodj"] }
```

No extra system dependencies. Binds UDP ports 50000 and 50002 — get operator approval before using on a production DJ network. The Sync tab shows the connected decks and which is the master.

### MIDI Timecode (`mtc` feature)

Decodes SMPTE timecode from any connected MIDI device. MTC is a position reference, not a BPM source — use it for timeline-locked visuals rather than beat-reactive effects.

```toml
[dependencies]
rustjay-engine = { git = "...", features = ["mtc"] }
```

No extra system dependencies. Listens on all MIDI ports simultaneously.

## Using multiple features

Any combination works:

```toml
rustjay-engine = { git = "...", features = ["link", "prodj", "mtc"] }
```

The user selects the active source at runtime from the Audio tab.

## Writing sync-aware plugins

Use `effective_bpm()` and `effective_beat_phase()` instead of the `audio.*` fields:

```rust
fn build_uniforms(&self, s: &MyState, engine: &EngineState) -> MyUniforms {
    MyUniforms {
        bpm:        engine.effective_bpm(),
        beat_phase: engine.effective_beat_phase(),
        // ...
    }
}
```

These dispatch on `engine.sync_source` automatically — your plugin works correctly regardless of which source the user has selected.

### Beat-locked animation

A common pattern: animate a value based on beat phase so it resets on each beat.

```rust
let phase = engine.effective_beat_phase(); // [0, 1)
let flash = (1.0 - phase).powf(4.0);      // bright on beat, decays quickly
```

In the shader:

```wgsl
let brightness = u.flash * 2.0 + base_brightness;
```

### BPM-locked oscillation

Use BPM to drive a shader oscillation without LFOs:

```rust
// Pass BPM and time to the shader and oscillate at a beat subdivision
let bpm   = engine.effective_bpm();
let phase = engine.effective_beat_phase();
MyUniforms { bpm, beat_phase: phase, .. }
```

```wgsl
// In shader: oscillate at 2× the beat rate
let osc = sin(u.beat_phase * 2.0 * 3.14159 * 2.0);
```

## Reading MIDI Timecode position

```rust
fn build_uniforms(&self, s: &MyState, engine: &EngineState) -> MyUniforms {
    let time_seconds = engine.mtc.position
        .as_ref()
        .map(|p| p.as_seconds_f64() as f32)
        .unwrap_or(0.0);
    MyUniforms { time_seconds, .. }
}
```
