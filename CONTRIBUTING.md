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

CI also runs:

- **Licences** (required): `cargo deny check licenses` against `deny.toml`, every
  feature on. A new licence is a decision: add it there with the reason.
- **Advisories** (required): `cargo audit`, only when a pull request changes
  `Cargo.lock`. A new advisory changes the result with no change here, so the
  weekly `advisories.yml` reports the rest as an issue instead of blocking
  unrelated work.
- **macOS** (reported, not required): the gates on macOS, where the Syphon,
  AVFoundation and VideoToolbox code is compiled.

A gate that wasn't run isn't a gate: if one can't run on your machine, say so in
the pull request. Don't weaken or remove a gate to make a change pass; fix the
cause.

## Fixing a bug

A fix brings a regression test that fails without it. If there's no seam to test
it at, say why in the pull request and open an issue for the seam. The pull
request carries a short escape note: what escaped, why the tests missed it, and
which gate now covers it (the template asks).

## Review

Pull requests that touch unsafe or FFI code, GPU interop (Bevy, wgpu-hal,
captured textures), network outputs (DMX, NDI, Syphon, Spout), recording, or
saved-file migrations get an adversarial review before merging: a second reviewer
tries to break the change, posts the verdict on the pull request, and the
findings are resolved first. Elsewhere it's optional.
