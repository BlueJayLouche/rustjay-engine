//! `cargo xtask <gate>`: the checks a change must pass. `gates` runs every
//! check the required CI jobs run, for the current OS; CI calls it too, so a
//! local run and CI agree by construction. See CONTRIBUTING.md.

mod beat_eval;
mod credits;
mod file_size;
mod layers;
mod wgsl;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = root();
    let result = match args.first().map(String::as_str) {
        Some("gates") => gates(&root),
        Some("beat-eval") => beat_eval::check(&root, args.get(1).map(String::as_str)),
        Some("credits") => credits::check(&root),
        Some("file-size") => file_size::check(&root),
        Some("layers") => layers::check(&root),
        Some("wgsl") => wgsl::check(&root),
        _ => Err(
            "usage: cargo xtask <gates | credits | file-size | layers | wgsl | beat-eval DIR>\n\
             gates runs everything CI requires, for this OS"
                .into(),
        ),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("\nxtask: {e}");
            ExitCode::FAILURE
        }
    }
}

/// The checkout being checked: the workspace above this crate.
///
/// Read when it runs, not when it's built: checkouts that share a target dir
/// share this binary, and `cargo run` names the one it ran for. The built-in
/// path is only for running the binary without cargo.
fn root() -> PathBuf {
    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")), PathBuf::from);
    manifest_dir
        .parent()
        .expect("xtask lives in the workspace")
        .to_path_buf()
}

type Gate = (&'static str, Vec<&'static str>);

/// One of the xtask's own checks.
type Check = fn(&Path) -> Result<(), String>;

/// What the required CI jobs run on this OS, in order: cheap checks first.
fn gate_list() -> Vec<Gate> {
    let windows = cfg!(target_os = "windows");
    let linux = cfg!(target_os = "linux");
    // decklink-input's build script needs Blackmagic's SDK on Windows.
    let exclude: &[&'static str] = if windows {
        &["--exclude", "decklink-input"]
    } else {
        &[]
    };
    let mut clippy = vec!["clippy", "--locked", "--workspace", "--all-targets"];
    clippy.extend(exclude);
    clippy.extend(["--", "-D", "warnings"]);
    let mut test = vec!["test", "--locked", "--workspace"];
    test.extend(exclude);
    let mut list: Vec<Gate> = vec![
        ("fmt", vec!["fmt", "--all", "--", "--check"]),
        ("clippy", clippy),
        // NDI is opt-in; grafton-ndi loads the runtime at run time, so it
        // builds without the SDK.
        (
            "clippy (ndi)",
            vec![
                "clippy",
                "--locked",
                "-p",
                "rustjay-engine",
                "--all-targets",
                "--features",
                "ndi",
                "--",
                "-D",
                "warnings",
            ],
        ),
    ];
    if linux {
        // The Raspberry Pi GLES2/EGL path is Linux-only and off by default; it
        // once shipped a syntax error unnoticed.
        list.push((
            "clippy (gles2)",
            vec![
                "clippy",
                "--locked",
                "-p",
                "rustjay-engine",
                "--lib",
                "--features",
                "gles2",
                "--",
                "-D",
                "warnings",
            ],
        ));
    }
    list.push(("test", test));
    if linux {
        // The kittest suites hide behind `egui`; their snapshots are Linux
        // (lavapipe) renders, so they run here only.
        list.push((
            "test (gui snapshots)",
            vec![
                "test",
                "--locked",
                "-p",
                "rustjay-gui",
                "--features",
                "egui",
            ],
        ));
    }
    list
}

fn gates(root: &Path) -> Result<(), String> {
    println!("gates: root {}", root.display());
    let own: [(&str, Check); 4] = [
        ("credits", credits::check),
        ("file-size", file_size::check),
        ("layers", layers::check),
        ("wgsl", wgsl::check),
    ];
    let mut passed = Vec::new();
    for (name, check) in own {
        println!("\n== {name}");
        check(root).map_err(|e| format!("gate `{name}` failed: {e}"))?;
        passed.push(name);
    }
    for (name, args) in gate_list() {
        println!("\n== {name}: cargo {}", args.join(" "));
        let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
            .args(&args)
            .current_dir(root)
            .status()
            .map_err(|e| format!("could not run cargo: {e}"))?;
        if !status.success() {
            return Err(format!(
                "gate `{name}` failed (passed: {})",
                passed.join(", ")
            ));
        }
        passed.push(name);
    }
    println!("\nall {} gates passed: {}", passed.len(), passed.join(", "));
    Ok(())
}

/// Files git tracks under `root`, as relative paths with `/` separators.
fn tracked(root: &Path, pathspec: &[&str]) -> Result<Vec<String>, String> {
    let out = Command::new("git")
        .arg("ls-files")
        .arg("-z")
        .arg("--")
        .args(pathspec)
        .current_dir(root)
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git ls-files failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|p| !p.is_empty())
        .map(str::to_owned)
        .collect())
}
