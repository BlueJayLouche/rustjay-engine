//! `cargo xtask beat-eval DIR`: the beat tracker on AUDIO_ML's eval set, once
//! with the DSP's activation (`flux`) and once with the model's (`model`).
//!
//! DIR holds the set: per render a mono WAV and its labels (`NAME.wav`,
//! `NAME.json`), each pinned below by its blake3 hash. Each render's scores
//! have a floor. A score under its floor fails; one over it fails too, until
//! its row is raised to match, so the floors only rise. Lowering a row is a
//! decision: the pull request says why.
//!
//! The scores are rustjay-audio-model's `score.py` beat and downbeat F (a beat
//! within 70 ms of a label, each label matched once) and onset F (an onset from
//! 30 ms before a label to 70 ms after).

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The eval set: each render, then the blake3 of its `.wav` and `.json`.
#[rustfmt::skip]
const SET: &[(&str, &str, &str)] = &[
    ("bass-grooves-basic01", "2d7e5444c1912fc900aa83e3bb0d7079c5205252e1105a1c1c7d4850fd10c02d", "cf0c75b31ddcf434b03dc180f98bff0a46385f4a272af1b43f5d204e9b2b5f6d"),
    ("bass-grooves-cr78", "f71a1c70fbd731c979dcf44a30e4c0dc94f6a5989c932adb373f18688482a607", "7953b02da54312c439eee98e9a119e83276acfd980cff1d34e8d07ff27b6c0f0"),
    ("crawdady-basic01", "b87a77259e93056eacdcf5a366b2e3e91e51eca091e0c2d301e1e5fad4e844db", "3ba4ef58665a7b2e13fb0f350a9becdb1b1c2a96e289309a1800dd3dd0943769"),
    ("crawdady-cr78", "ec6c571c931a100a294b871c6dc9b961f20bd3b874957ef8ae57fe6fcfad6ed4", "c082c551f655b14e265aaf2d426910c752cbee10f7d9cca64635836629e02a2c"),
    ("dolla-inspired-basic01", "e352b02f760d0bb291dec1921f3ccdc08c516a1a9dd96eb2da1f1b8e1bbc48e8", "183d5c59f048b8f2efa1c449651490587db40c83358cd10263cc5889fa045593"),
    ("dolla-inspired-cr78", "df58db5693ad63892dc34d964b0d1e358c4aa817a985ce1c66944f00c3e4364a", "5eab504a0916774cc667241425ba02f9b3f28275cd0d172ab4ad603e620a8079"),
    ("knife-inspired-basic01", "367e2913fff7c7faf1072312c68740b0cdd5a9383386605f21a90adaa37d7e68", "6910e3efe7d70ca7a3d747422852f12d8198977b8af3974bd5c7a72b0884daad"),
    ("knife-inspired-cr78", "cce0f431bbb85d94334faf76ab7eeb8ab28604a604de6b9ef8a6cb21cc1a53e8", "6904cc0899209768e091eb8cd13322760a2cee4f2b62ff4b7a911a5c001e24e0"),
    ("proggy-basic01", "dfb82d229bfd4d8a62fab1b37317fee43875915acdfd354a8a544373d6aff5ac", "e29e7c2903faf60a88ec44919a58b94c8855f9d6ce95ca3596cbf1220284ab62"),
    ("proggy-cr78", "7ce3c6c01ef43dab678ff518e5015ce6c828d85d6eee97232881dcde7c2a9e91", "39cf26d0c8a5f8d48e8d6707e48f7061f24b484a3d168df825f265191c4afe9f"),
];

const SCORES: [&str; 5] = ["beat F", "downbeat F", "kick F", "snare F", "hats F"];

/// Per render and activation, the floor of each of `SCORES`.
///
/// ponytail: measured on macOS (arm64). Another platform's libm can move a
/// beat across a window's edge; when CI runs this on Linux, measure them there.
#[rustfmt::skip]
const FLOORS: &[(&str, &str, [f64; 5])] = &[
    ("bass-grooves-basic01", "flux", [0.965, 0.000, 0.645, 0.355, 0.667]),
    ("bass-grooves-basic01", "model", [0.959, 0.000, 0.983, 0.000, 0.943]),
    ("bass-grooves-cr78", "flux", [0.618, 0.000, 0.587, 0.401, 0.767]),
    ("bass-grooves-cr78", "model", [0.965, 0.000, 0.997, 0.000, 0.965]),
    ("crawdady-basic01", "flux", [0.983, 0.804, 0.829, 0.227, 0.925]),
    ("crawdady-basic01", "model", [0.983, 0.720, 0.980, 0.656, 0.921]),
    ("crawdady-cr78", "flux", [0.974, 0.521, 0.528, 0.239, 0.913]),
    ("crawdady-cr78", "model", [0.984, 0.500, 0.761, 0.347, 0.964]),
    ("dolla-inspired-basic01", "flux", [0.985, 0.381, 0.645, 0.483, 0.895]),
    ("dolla-inspired-basic01", "model", [0.966, 0.329, 0.950, 0.698, 0.952]),
    ("dolla-inspired-cr78", "flux", [0.990, 0.000, 0.448, 0.368, 0.960]),
    ("dolla-inspired-cr78", "model", [0.966, 0.000, 0.785, 0.594, 0.951]),
    ("knife-inspired-basic01", "flux", [0.959, 0.776, 0.403, 0.499, 0.401]),
    ("knife-inspired-basic01", "model", [0.986, 0.841, 0.671, 0.249, 0.461]),
    ("knife-inspired-cr78", "flux", [0.638, 0.567, 0.363, 0.342, 0.379]),
    ("knife-inspired-cr78", "model", [0.660, 0.011, 0.585, 0.407, 0.358]),
    ("proggy-basic01", "flux", [0.987, 0.844, 0.697, 0.302, 0.674]),
    ("proggy-basic01", "model", [0.987, 0.844, 0.938, 0.095, 0.568]),
    ("proggy-cr78", "flux", [0.710, 0.504, 0.512, 0.192, 0.889]),
    ("proggy-cr78", "model", [0.986, 0.565, 0.765, 0.260, 0.937]),
];

const WINDOW: f64 = 0.07;

pub fn check(root: &Path, dir: Option<&str>) -> Result<(), String> {
    let dir = Path::new(dir.ok_or("usage: cargo xtask beat-eval DIR (the eval set: AUDIO_ML.md)")?);
    let mut problems = Vec::new();
    for (name, wav, json) in SET {
        for (ext, pinned) in [("wav", wav), ("json", json)] {
            let path = dir.join(format!("{name}.{ext}"));
            let bytes = std::fs::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let hash = blake3::hash(&bytes).to_hex();
            if hash.as_str() != *pinned {
                problems.push(format!(
                    "{}: blake3 {hash}, pinned {pinned}",
                    path.display()
                ));
            }
        }
    }
    if problems.is_empty() {
        problems = score(&listen(root)?, dir)?;
    }
    if problems.is_empty() {
        println!("beat-eval: {} renders, every score at its floor", SET.len());
        return Ok(());
    }
    for p in &problems {
        eprintln!("  {p}");
    }
    Err(format!("{} problem(s)", problems.len()))
}

/// Runs every render through `listen`, prints the scores as `FLOORS` rows, and
/// returns how they differ from the floors.
fn score(listen: &Path, dir: &Path) -> Result<Vec<String>, String> {
    let runs: Vec<_> = SET
        .iter()
        .flat_map(|(name, ..)| ["flux", "model"].map(|mode| (*name, mode)))
        .collect();
    let results: Vec<Result<[f64; 5], String>> = std::thread::scope(|s| {
        let handles: Vec<_> = runs
            .iter()
            .map(|&(name, mode)| s.spawn(move || run(listen, dir, name, mode)))
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().expect("a run panicked"))
            .collect()
    });
    let mut problems = Vec::new();
    for (&(name, mode), got) in runs.iter().zip(results) {
        let got = got?;
        let row = got.map(|x| format!("{x:.3}")).join(", ");
        println!("    ({name:?}, {mode:?}, [{row}]),");
        let Some((.., floor)) = FLOORS.iter().find(|(n, m, _)| (*n, *m) == (name, mode)) else {
            problems.push(format!("{name} {mode}: no floor row"));
            continue;
        };
        for ((score, got), floor) in SCORES.iter().zip(got).zip(floor) {
            let (got_k, floor_k) = ((got * 1000.0).round(), (floor * 1000.0).round());
            if got_k < floor_k {
                problems.push(format!(
                    "{name} {mode} {score}: {got:.3}, under its floor {floor:.3}"
                ));
            } else if got_k > floor_k {
                problems.push(format!(
                    "{name} {mode} {score}: {got:.3}, over its floor {floor:.3}: raise the row"
                ));
            }
        }
    }
    for (name, mode, _) in FLOORS {
        if !runs.contains(&(*name, *mode)) {
            problems.push(format!(
                "{name} {mode}: a floor row for a render not in the set"
            ));
        }
    }
    Ok(problems)
}

/// `listen`, built in release: the analysis as the engine runs it.
fn listen(root: &Path) -> Result<PathBuf, String> {
    let out = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args([
            "build",
            "--release",
            "--locked",
            "-p",
            "rustjay-audio",
            "--example",
            "listen",
        ])
        .arg("--message-format=json-render-diagnostics")
        .current_dir(root)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|e| format!("could not run cargo: {e}"))?;
    if !out.status.success() {
        return Err("building listen failed".into());
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["target"]["name"] == "listen")
        .find_map(|v| v["executable"].as_str().map(PathBuf::from))
        .ok_or_else(|| "cargo built no listen executable".into())
}

fn run(listen: &Path, dir: &Path, name: &str, mode: &str) -> Result<[f64; 5], String> {
    let out = Command::new(listen)
        .arg("--file")
        .arg(dir.join(format!("{name}.wav")))
        .args((mode == "model").then_some("--ml"))
        .output()
        .map_err(|e| format!("could not run listen: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "listen on {name} ({mode}): {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let labels: Value = std::fs::read(dir.join(format!("{name}.json")))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .ok_or_else(|| format!("{name}.json: unreadable"))?;
    let (mut beats, mut downs, mut onsets) = (vec![], vec![], [vec![], vec![], vec![]]);
    // kind,t,beats,beat_in_bar,bpm,confidence,locked
    for line in String::from_utf8_lossy(&out.stdout).lines().skip(1) {
        let f: Vec<&str> = line.split(',').collect();
        let t: f64 = f.get(1).and_then(|t| t.parse().ok()).unwrap_or(f64::NAN);
        match f[0] {
            "beat" => {
                beats.push(t);
                if f.get(3) == Some(&"0") {
                    downs.push(t);
                }
            }
            "kick" => onsets[0].push(t),
            "snare" => onsets[1].push(t),
            "hats" => onsets[2].push(t),
            _ => {}
        }
    }
    let times = |v: &Value| -> Vec<f64> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_f64)
            .collect()
    };
    Ok([
        f_measure(&beats, &times(&labels["beats"])),
        f_measure(&downs, &times(&labels["downbeats"])),
        onset_f(&onsets[0], &times(&labels["onsets"]["Kick"])),
        onset_f(&onsets[1], &times(&labels["onsets"]["Clap"])),
        onset_f(&onsets[2], &times(&labels["onsets"]["Hats"])),
    ])
}

fn f(hits: usize, found: usize, truth: usize) -> f64 {
    let (p, r) = (
        hits as f64 / found.max(1) as f64,
        hits as f64 / truth.max(1) as f64,
    );
    if p + r > 0.0 {
        2.0 * p * r / (p + r)
    } else {
        0.0
    }
}

/// `score.py`'s: each found time takes its nearest label, if that's within
/// the window and not taken.
fn f_measure(found: &[f64], truth: &[f64]) -> f64 {
    if truth.is_empty() {
        return 0.0;
    }
    let mut used = vec![false; truth.len()];
    let mut hits = 0;
    for &t in found {
        let i = truth.partition_point(|&b| b < t);
        let j = [i.saturating_sub(1), i.min(truth.len() - 1)]
            .into_iter()
            .min_by(|&a, &b| (truth[a] - t).abs().total_cmp(&(truth[b] - t).abs()))
            .expect("two candidates");
        if (t - truth[j]).abs() <= WINDOW && !used[j] {
            used[j] = true;
            hits += 1;
        }
    }
    f(hits, found.len(), truth.len())
}

/// The harness's onset F: labels rounded to 0.1 ms and deduplicated; each
/// onset takes the first free label of the next three from 70 ms back, if it
/// came 30 ms before it to 70 ms after.
fn onset_f(found: &[f64], labels: &[f64]) -> f64 {
    let mut truth: Vec<f64> = labels.iter().map(|t| (t * 1e4).round() / 1e4).collect();
    truth.sort_by(f64::total_cmp);
    truth.dedup();
    let mut used = vec![false; truth.len()];
    let mut hits = 0;
    for &t in found {
        let i = truth.partition_point(|&b| b < t - WINDOW);
        if let Some(j) = (i..truth.len().min(i + 3))
            .find(|&j| (-0.03..=WINDOW).contains(&(t - truth[j])) && !used[j])
        {
            used[j] = true;
            hits += 1;
        }
    }
    f(hits, found.len(), truth.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `score.py --check`'s cases, a doubled beat, and the onset window's edges.
    #[test]
    fn scores_as_the_harness_does() {
        let truth: Vec<f64> = (0..16).map(|i| f64::from(i) * 0.5).collect();
        let on: Vec<f64> = truth.iter().map(|t| t + 0.015).collect();
        assert_eq!(f_measure(&on, &truth), 1.0);
        let off: Vec<f64> = truth.iter().map(|t| t + 0.25).collect();
        assert_eq!(f_measure(&off, &truth), 0.0);
        let twice: Vec<f64> = on.iter().flat_map(|&t| [t, t + 0.01]).collect();
        assert!((f_measure(&twice, &truth) - 2.0 / 3.0).abs() < 1e-12);
        assert_eq!(f_measure(&on, &[]), 0.0);
        // 25 ms early and 65 ms late count; 35 ms early and 80 ms late don't.
        let labels = [1.0, 2.0, 3.0, 4.0, 4.0];
        let f = onset_f(&[0.975, 2.065, 2.965, 4.08], &labels);
        assert!((f - 0.5).abs() < 1e-12, "{f}");
    }
}
