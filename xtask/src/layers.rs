//! Engine crates depend only on lower layers. A new workspace library crate
//! needs a row here, and a dependency that crosses upward fails.

use std::path::Path;
use std::process::Command;

/// Every engine library crate and its layer. A crate may depend on crates of
/// a lower layer only. Apps (examples, ledmap-studio, xtask) may depend on
/// anything and are not listed.
const LAYERS: &[(&str, u8)] = &[
    ("rustjay-core", 0),
    ("rustjay-lighting", 0),
    ("rustjay-imgui-wgpu", 0),
    ("rustjay-audio", 1),
    ("rustjay-control", 1),
    ("rustjay-isf", 1),
    ("rustjay-ledmap", 1),
    ("rustjay-projection", 1),
    ("rustjay-sync", 1),
    ("rustjay-spatial", 1),
    ("rustjay-io", 2),
    ("rustjay-api", 2),
    ("rustjay-presets", 2),
    ("rustjay-laser", 2),
    ("rustjay-render", 3),
    ("rustjay-gui", 3),
    ("rustjay-mixer", 4),
    ("rustjay-engine", 5),
];

pub fn check(root: &Path) -> Result<(), String> {
    let out = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args([
            "metadata",
            "--format-version",
            "1",
            "--no-deps",
            "--offline",
        ])
        .current_dir(root)
        .output()
        .map_err(|e| format!("could not run cargo metadata: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "cargo metadata failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let meta: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("cargo metadata: {e}"))?;
    let packages = meta["packages"].as_array().cloned().unwrap_or_default();
    let layer = |name: &str| LAYERS.iter().find(|(n, _)| *n == name).map(|(_, l)| *l);
    let mut problems = Vec::new();
    for package in &packages {
        let name = package["name"].as_str().unwrap_or_default();
        let manifest = package["manifest_path"].as_str().unwrap_or_default();
        let is_library_crate = manifest.contains("/crates/") || manifest.contains("\\crates\\");
        let Some(own) = layer(name) else {
            if is_library_crate && name.starts_with("rustjay-") {
                problems.push(format!(
                    "{name}: a new engine crate: give it a layer in xtask/src/layers.rs"
                ));
            }
            continue;
        };
        for dep in package["dependencies"].as_array().into_iter().flatten() {
            // Dev-dependencies (tests) may reach anywhere.
            if dep["kind"].as_str() == Some("dev") {
                continue;
            }
            let dep_name = dep["name"].as_str().unwrap_or_default();
            if let Some(theirs) = layer(dep_name)
                && theirs >= own
            {
                problems.push(format!(
                    "{name} (layer {own}) depends on {dep_name} (layer {theirs}): only lower layers"
                ));
            }
        }
    }
    crate::file_size::finish("layers", LAYERS.len(), problems)
}
