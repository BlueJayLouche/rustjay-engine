# Contributing

Pull requests are small, focused, and written in the style of the code around
them. `main` only takes a pull request whose required checks are green.

## The gates

```sh
cargo xtask gates
```

runs every check the required CI jobs run, for the OS you're on, and stops at
the first failure. CI runs the same command (`.github/workflows/ci.yml`, through
the shared `rust-gates.yml`), so if it passes here it passes there. Run it
before opening a pull request.

| Gate | Command | What it proves |
|---|---|---|
| credits | `cargo xtask credits` | Every bundled ISF shader has a `CREDIT` in its header and every font sits beside its licence. The shaders that arrived uncredited are listed in `xtask/src/credits.rs`; the list only shrinks. |
| file-size | `cargo xtask file-size` | No Rust file over 1500 lines. Files over it today are listed with their size in `xtask/src/file_size.rs`: they may not grow, and a row goes once its file is under. Split by concern; never raise a row. |
| layers | `cargo xtask layers` | Engine crates depend only on lower layers (`xtask/src/layers.rs`). A new crate needs a row. |
| wgsl | `cargo xtask wgsl` | The standalone WGSL shaders parse and validate as wgpu would. |
| fmt | `cargo fmt --all -- --check` | rustfmt-clean. |
| clippy | `cargo clippy --locked --workspace --all-targets -- -D warnings` | No warnings, on this OS's code paths (`--exclude decklink-input` on Windows, which needs Blackmagic's SDK). |
| clippy (ndi), clippy (gles2, Linux) | `-p rustjay-engine --features ndi` / `--features gles2` | The opt-in paths the workspace build skips. |
| test | `cargo test --locked --workspace` | The tests. |
| test (gui snapshots, Linux) | `cargo test --locked -p rustjay-gui --features egui` | The kittest UI snapshots, which are Linux (lavapipe) renders. |

Not in `gates` yet: `cargo xtask beat-eval DIR`, which runs the beat tracker
on AUDIO_ML's eval set against per-render floors that only rise. Run it on a
change to `rustjay-audio`'s analysis or model weights, and paste the rows it
prints in the pull request. AUDIO_ML.md says where the set is and how the
floors move.

CI also runs:

- **Licences** (required): `cargo deny check licenses` against `deny.toml`, every
  feature on. A new licence is a decision: add it there with the reason.
- **Advisories** (required): `cargo audit`, only when a pull request changes
  `Cargo.lock`. A new advisory changes the result with no change here, so the
  weekly `advisories.yml` reports the rest as an issue instead of blocking
  unrelated work.
- **macOS** (reported, not required): the gates on macOS, where the Syphon,
  AVFoundation and VideoToolbox code is compiled. If the job never gets a runner,
  merge on the required checks plus `cargo xtask gates` run on a Mac, and say so
  on the pull request.

A gate that wasn't run isn't a gate: if one can't run on your machine, say so in
the pull request. Don't weaken or remove a gate to make a change pass; fix the
cause.

The GPU tests are opt-in (`RUSTJAY_GPU_TESTS=1`) and CI doesn't run them. If a
change touches what they cover, run them and paste their output in the pull
request.

Each worktree needs its own `CARGO_TARGET_DIR`. Checkouts that share one share
the `xtask` binary, so a checkout can run the other's version of the gates. The
first line, `gates: root …`, names the checkout being checked.

## Fixing a bug

A fix brings a regression test that fails without it: run it before the fix,
see it fail by assertion (not by a compile error or a panic elsewhere), and
say in the pull request what it printed. A test that still passes with the fix
removed guards nothing. When the fix adds an API, so the test can't compile
without it, a negative control that restores the old behaviour behind the new
signature counts; one that still passes is reported as such. If there's no seam
to test it at, say why in the pull request and open an issue for the seam. The
pull request carries a short escape note: what escaped, why the tests missed it,
which gate now covers it, and the class of defect that gate covers. One test over
the class (a table, a scan) beats one test per instance (the template asks).

## Review

Pull requests that touch unsafe or FFI code, GPU interop (Bevy, wgpu-hal,
captured textures), network outputs (DMX, NDI, Syphon, Spout), recording,
real-time audio (the cpal callback and anything it calls, lock-free queues),
sizes from an external sender (network or IPC frame and buffer sizes) that
become GPU resources, or saved-file migrations get an adversarial review before
merging: a second reviewer tries to break the change, posts the verdict on the
pull request, and the findings are resolved first. Elsewhere it's optional.

The reviewer starts fresh and works from a brief, never from the author's
reasoning, which would bias the review:

- **Gets:** the diff, the base it applies to, and the authority for the area
  (the wgpu, NDI, Syphon or Spout docs and headers; the saved-file format
  before the change). For an engine API built for a host app, the host's use of
  it is authority too. Not the pull request's rationale.
- **Falsifies:** the change's claim, stated in one sentence. At least: every
  path that drops a GPU resource, stream or socket, and the thread it runs on;
  frame-timing claims ("after the next frame") against what the device gives; a
  lock or channel after a panic on the far side; callbacks that take a lock the
  caller holds; anything on the real-time audio thread that allocates, locks or
  blocks; an external size that reaches a GPU allocation unchecked; tests that
  pass while the claim is false (they never reach the path, or they're opt-in
  GPU tests CI skips); old saved files loading, and new ones loading on the last
  release.
- **Reports:** per finding, severity, `file:line`, the input or event sequence,
  the expected result and its authority, and the observed result. Also what it
  probed and found sound, so a clean report shows its coverage.

A crash, lost data (a recording, a saved show), a hang, unsound `unsafe`, or a
glitch on a live output in normal use blocks the merge. Anything else becomes
an issue, and so does a defect the change doesn't touch or claim, even if it
meets that bar. A rejected finding gets a one-line reason on the pull request,
so nobody raises it again unknowingly.
