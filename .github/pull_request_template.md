## What and why

<!-- One paragraph. Link the issue: "Fixes #N". -->

## Gates

- [ ] `cargo xtask gates` passes locally (OS: )
- [ ] Gates I couldn't run here, and why:
- [ ] Touches what the `RUSTJAY_GPU_TESTS=1` tests cover: ran them, output below

## For a bug fix

<!-- Delete this section if it isn't one. -->

- **What escaped:**
- **Why the tests missed it:**
- **The gate that covers it now:** <!-- the regression test, which fails without the fix; or why there's no seam, and the issue for one -->
- **What it printed before the fix:** <!-- the failing assertion, verbatim -->
- **The class it covers:** <!-- the family of defect, not just this instance -->

## AI use

<!-- Delete this section if no AI tool touched the change. -->

- **Tool and model:**
- **What it did:** <!-- one or two sentences: what it was asked to do -->
- **What a person checked:** <!-- design calls, security, dependencies, config; and what was rejected -->

## Review

- [ ] Touches unsafe/FFI, GPU interop, network outputs, recording, real-time audio, externally sized GPU resources, or saved-file migrations: adversarial review posted and resolved
