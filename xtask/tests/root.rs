//! The gates check the checkout that ran them.
//!
//! Two checkouts sharing a `CARGO_TARGET_DIR` share one `xtask` binary, so a
//! root compiled into it names whichever checkout built it last: one checkout
//! then passed the other's gates. `cargo run` tells the binary which manifest
//! it was run for, at run time; this runs the binary as if from another
//! checkout and expects that checkout.

use std::process::Command;

#[test]
fn gates_check_the_checkout_that_ran_them() {
    // Doesn't exist, so the first gate fails at once and nothing else runs.
    let other = std::env::temp_dir().join("xtask-root-test-checkout");
    let out = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("gates")
        .env("CARGO_MANIFEST_DIR", other.join("xtask"))
        .output()
        .expect("run xtask");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        stdout.lines().next(),
        Some(format!("gates: root {}", other.display()).as_str()),
        "xtask checked a different checkout from the one that ran it"
    );
}
