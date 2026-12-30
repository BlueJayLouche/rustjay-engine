# Spatial example

Embedded-Bevy Spatial Scene integration example for rustjay-engine. The scene
itself, glTF import, probes and DMX packing live in the `rustjay-spatial` crate;
this example is a thin host that configures it from `SPATIAL_*` environment
variables. It proves one
shared wgpu instance/adapter/device/queue and both texture directions without CPU
frame copies:

- A Bevy camera renders a 1920×1080 scene directly into the target supplied by
  rustjay, without overwriting the engine's input texture.
- The active rustjay input is used by a Bevy `StandardMaterial` and sampled as
  Projected Volumetric Input by the probe compute shader. A generated rustjay GPU
  source animates the scene when no external input is active.
- Input generation changes update the image metadata, rebind all probe fields and
  invalidate the material. Removing the input restores the generated fallback.
- External `GpuImage` injection is ordered after Bevy image preparation and before
  material preparation, so material bind groups see the rustjay allocation.
- The engine-owned Show Clock is sampled once per frame and shared with modulation,
  fallback animation, mesh rotation and probe evaluation.
- Generated Fixtures own ordered Spatial Probes. Radial, noise and projected fields
  run as ordered compute dispatches into linear `vec4<f32>` probe colours.
- Four-slot asynchronous readback is bounded, skips rather than queues when all
  slots are pending, and selects the newest completed frame.
- Completed colours drive a live gizmo preview and existing rustjay-lighting DMX
  packing and transport.

## Run

```sh
cargo run -p spatial
RUST_LOG=info cargo run --profile profiling -p spatial
```

Select a real webcam input by its device index:

```sh
SPATIAL_WEBCAM=0 RUST_LOG=info cargo run -p spatial
```

To diagnose input routing without the Bevy mesh scene, present the active input
directly:

```sh
SPATIAL_WEBCAM=0 SPATIAL_SHOW_INPUT=1 cargo run -p spatial
```

## Import and map an LED-bar model

Run the included twelve-edge cube with generated content:

```sh
SPATIAL_MODEL=crates/rustjay-spatial/assets/led-cube.gltf \
SPATIAL_GENERATED=1 RUST_LOG=info cargo run -p spatial
```

`SPATIAL_GENERATED=1` forces the generated source even if a webcam was saved as
active in the example's settings. To see only the projected source, without the
radial and noise demonstration fields:

```sh
SPATIAL_MODEL=crates/rustjay-spatial/assets/led-cube.gltf \
SPATIAL_GENERATED=1 SPATIAL_CONTENT=projected \
RUST_LOG=info cargo run -p spatial
```

Replace `SPATIAL_GENERATED=1` with `SPATIAL_WEBCAM=0` to project a real input.
The cube has 12 bars with 30 RGB pixels each (360 probes). Each bar uses 91 DMX
channels including its dimmer. Five bars fit per universe, so `LED_00` starts at
Art-Net universe 0 channel 1, `LED_05` at universe 1 channel 1, and `LED_10` at
universe 2 channel 1. Startup logs list every bar's patch.

To use your own model, export SolidCraft through Blender or another converter as
`.gltf` or `.glb`, then annotate the bar nodes:

- Name each LED-bar mesh or empty `LED_...`.
- Put its origin at the bar midpoint. Its local **+Y axis** runs from pixel 0
  toward the last pixel. Parent transforms are honoured.
- Add numeric custom properties `pixels` (1–170) and `length` (metres, greater
  than zero). In Blender these are Object Custom Properties; enable custom
  properties/extras in the glTF exporter.
- Optionally add a custom property `port` (text or a number), the controller
  output the bar is wired to. Bars are patched in scene order, as the startup
  log lists them, and a bar on another port than the one before it starts at
  channel 1 of the next universe, so keep each port's bars together. Bars
  without a `port` count as one port of their own.
- Name a mesh (or a node above meshes) `SURFACE_<name>` to make it a surface: the
  host shows a picture on it through the meshes' UVs, so they must be
  UV-unwrapped. This example shows its input on every surface; with no live
  input, surfaces stay blank. The sample's backdrop is `SURFACE_Main`.
- Name a perspective camera `PROJECTOR_<name>` to place the virtual projector a
  host names `<name>` (one it names without a camera stands in, aimed at the
  origin; a camera it doesn't name is left out). The host throws a picture from
  it onto the set (its node's -Z, with the camera's
  vertical field of view), lighting the faces turned towards it, and can have
  the LEDs take its light instead of the flat projection. This example throws
  its input from every projector; `SPATIAL_PROJECTORS=1` points the LEDs at
  them. The sample's is `PROJECTOR_Projector`, in front of the cube.
- See `crates/rustjay-spatial/assets/led-cube.gltf` for a complete single-file example.

Select the resulting file with an absolute or repository-relative path:

```sh
SPATIAL_MODEL=/path/to/cube.gltf SPATIAL_GENERATED=1 \
RUST_LOG=info cargo run -p spatial
```

Fixture order follows glTF scene-node order. Patching is automatic, RGB-only in
this example, and never splits a bar across universes.

The default generated scene contains 100 Fixtures with 100 RGB probes and one dimmer each
(10,000 probes). The first Fixture starts at Art-Net universe 0, channel 1, and
Fixtures are never split across universes.

The preview draws at most 1,000 evenly distributed probes regardless of workload.
Disable only the gizmos when isolating mesh rendering:

```sh
SPATIAL_PROBE_PREVIEW=0 cargo run --profile profiling -p spatial
```

For the 100,000-probe stress case:

```sh
SPATIAL_FIXTURES=1000 RUST_LOG=info cargo run --profile profiling -p spatial
```

Profiling reports p50/p95/p99 FPS and frame/update times, plus evaluation,
readback and DMX-pack counters after the warm-up period.

## Measured local gate

Optimized runs on the local macOS Metal host met the 1080p60 presentation and
44 Hz probe/DMX targets with no skipped evaluations. These are short integration
measurements, not cross-platform or long-run soak results.

At the 10-second report, the final binary produced:

- **100 Fixtures / 10,000 probes:** 421 evaluations, 421 DMX frames, zero skips;
  FPS p50/p95/p99 59.973/60.113/60.113; frame 16.674/16.695/16.695 ms;
  Bevy update 2.482/3.132/3.423 ms; probe update 0.596/0.823/1.042 ms.
  Last DMX pack 0.656 ms; readback age 17.58 ms.
- **1,000 Fixtures / 100,000 probes:** 428 evaluations, 428 DMX frames, zero skips;
  FPS p50/p95/p99 59.999/60.474/60.474; frame 16.667/16.800/16.800 ms;
  Bevy update 2.100/2.322/2.395 ms; probe update 3.825/4.132/4.202 ms.
  Last DMX pack 3.931 ms; readback age 20.84 ms.

Readback age was typically one 44 Hz evaluation interval in repeated runs, with
occasional two-interval samples. DMX pack and readback age log the latest sample,
not percentiles.

Art-Net transmission is disabled by default. Enable it explicitly with an IPv4
unicast address or `broadcast`:

```sh
SPATIAL_ARTNET_IP=192.168.1.50 cargo run --profile profiling -p spatial
SPATIAL_ARTNET_IP=broadcast cargo run --profile profiling -p spatial
```

`SPATIAL_ARTNET_IP` must be a valid IPv4 address or `broadcast`. sACN is also
opt-in and uses `SPATIAL_SACN_IP` with an IPv4 unicast address or `multicast`.
The sACN frame shifts every universe up by one, so Art-Net universe 0 maps to
sACN universe 1:

```sh
SPATIAL_SACN_IP=192.168.1.50 cargo run --profile profiling -p spatial
SPATIAL_SACN_IP=multicast cargo run --profile profiling -p spatial
```

## Current scope and remaining evidence

This is an integration example, not the KOVVBOJ editor. It consumes rustjay's
selected engine input and file-based glTF fixture metadata, but KOVVBOJ mixer
routing and Spatial Scene selection remain integration work. Scene persistence,
visual fixture authoring/editing, command undo, MCP commands and a general node
graph are later milestones. The node graph remains an optional stretch goal.

The included cube's imported meshes, ordered probe preview, projected generated
input and three-universe DMX packing have been visually and automatically verified.
A webcam run confirmed live input binding, resolution/generation changes and
44 Hz probe/DMX production. Visual camera validation is blocked on this host:
both an independent FFmpeg capture and the Spatial Scene diagnostic showed black
camera output. The generated fallback remains visually verified.

Physical fixture colour order and node behaviour require a hardware pass. Windows,
Linux, other GPUs, actual network transmission from this example and long-run
performance have not been verified. Art-Net and sACN loopback behaviour is covered
by rustjay-lighting tests. Architectural decisions may be reopened when integration,
profiling, hardware or usability evidence changes.
