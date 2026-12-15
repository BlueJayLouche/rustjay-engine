# Embed Bevy for Spatial Scenes

**Status: accepted for the integration example; re-openable on new evidence**

rustjay will support a general three-dimensional Spatial Scene rather than adding an LED-only viewport. Bevy ECS owns the live scene, while rustjay retains the event loop, application lifecycle, Show Clock, mixer, modulation, UI and output routing. Bevy runs without its winit or pipelined-rendering plugins and shares one wgpu instance, adapter, device and queue with rustjay. This preserves the existing engine and avoids maintaining two mutable scene graphs.

Cameras render surfaces; Spatial Probes evaluate Volumetric Content at fixture positions. Probe evaluation uses ordered compute dispatches and compact linear-colour buffers with bounded asynchronous readback, not dense voxel textures. Existing rustjay colour conversion, Fixture patching and Art-Net/sACN transmission remain the output path.

The alternatives were a bespoke wgpu scene renderer, a full migration to a Bevy-owned application, and separate processes with texture transport. The first would duplicate mature scene/asset machinery, the second would replace the existing application lifecycle, and the third would add latency and deployment complexity without helping the core probe operation.

The implementation starts as `examples/spatial` and may become a reusable crate when KOVVBOJ is a second consumer. Generic `EffectPlugin` feature negotiation, full-GPU initialization and the shared Show Clock are the core-engine seams used by the example; existing `init(device, queue)` plugins remain compatible.

## Evidence and consequences

macOS Metal runs have demonstrated both GPU texture directions without CPU frame copies. Bevy renders a mesh scene directly into the target supplied by rustjay rather than replacing the engine input. The active rustjay input is injected into Bevy's render schedule after normal image preparation and before material preparation; a generated source is the no-input fallback. Source generation changes update metadata, rebind material and probe inputs, and input removal restores the fallback. The same engine-sampled Show Clock timestamp drives modulation, scene animation and probes.

The generated fallback and direct target presentation have been visually verified. File-based glTF import now turns named `LED_*` nodes into variable-length RGB fixtures using midpoint, +Y direction, pixel count and metre length metadata. A twelve-bar sample cube verified imported mesh rendering, 360 ordered probes, projected input and automatic packing across Art-Net universes 0–2. This establishes a SolidCraft-to-Blender-to-Spatial-Scene test path; visual fixture authoring and persistence remain separate work.

A live webcam run confirmed input binding, 1920×1080 to 1280×720 resolution changes and continuing 44 Hz probe/DMX production. Camera imagery could not be visually validated: both Spatial Scene and an independent FFmpeg capture produced black output from the selected device. This is recorded as a source/device limitation, not evidence of correct visible camera mapping.

The final optimized 1920×1080 runs met the 60 fps presentation and 44 Hz probe/DMX targets with zero skipped evaluations:

- At 10,000 probes, the 10-second report contained 421 evaluations and 421 DMX frames. Frame-time p50/p95/p99 was 16.674/16.695/16.695 ms; Bevy update was 2.482/3.132/3.423 ms; probe update was 0.596/0.823/1.042 ms.
- At 100,000 probes, the 10-second report contained 428 evaluations and 428 DMX frames. Frame-time p50/p95/p99 was 16.667/16.800/16.800 ms; Bevy update was 2.100/2.322/2.395 ms; probe update was 3.825/4.132/4.202 ms.

Readback is bounded to four slots, skips rather than building an unbounded queue, and accepts only the newest completed frame. (It was two: inside KOVVBOJ at about 50 fps a readback waits behind the host's own GPU work, and two slots skipped four evaluations in five. Four keeps it bounded; the cost is colours a frame or two older under load.) The render size is the host's, not a fixed 1080p. Art-Net universe 0 and sACN universe 1 remain distinct output mappings, and Fixtures never split across universes.

This accepts the seam for the example, not production completion. KOVVBOJ mixer-source routing and Spatial Scene selection, physical fixtures, Windows/Linux, other GPUs, long-run stability and editing usability remain unverified. Persistence, command-based undo, MCP and KOVVBOJ's egui-hosted Editor View are later milestones. A node graph is an optional stretch goal. Decisions can be renegotiated if integration, performance, hardware or editing evidence shows a better seam.
