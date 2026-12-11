//! No Rust file over the budget. Files over it today are listed with their
//! size and may only shrink; the list may only get shorter.

use std::path::Path;

/// Lines a Rust file may have, counted as `wc -l` does.
const BUDGET: usize = 1500;

/// Files over the budget when the gate arrived, at their size then. A file
/// may not grow past its row; once it is at or under the budget (or gone),
/// its row must be removed. Split by concern, never raise a row.
const OVER_BUDGET: &[(&str, usize)] = &[
    ("crates/rustjay-core/src/modulation.rs", 3392),
    ("crates/rustjay-mixer/src/lib.rs", 2776),
    ("crates/rustjay-gui/src/egui_control_gui.rs", 2054),
    ("crates/rustjay-projection/src/warp.rs", 1933),
    ("crates/rustjay-isf/src/effect.rs", 1813),
    ("crates/rustjay-core/src/state.rs", 1775),
    ("crates/rustjay-isf/src/compile.rs", 1739),
    ("examples/waaaves/src/params/descriptors.rs", 1666),
    ("crates/rustjay-engine/src/gles2.rs", 1600),
];

pub fn check(root: &Path) -> Result<(), String> {
    let files = crate::tracked(root, &["crates/*.rs", "examples/*.rs", "xtask/*.rs"])?;
    let mut problems = Vec::new();
    for path in &files {
        let text = std::fs::read_to_string(root.join(path)).unwrap_or_default();
        let lines = text.matches('\n').count();
        match OVER_BUDGET.iter().find(|(p, _)| p == path) {
            Some((_, allowed)) if lines > *allowed => problems.push(format!(
                "{path}: {lines} lines, over its {allowed}-line row: split it by concern"
            )),
            Some(_) if lines <= BUDGET => problems.push(format!(
                "{path}: {lines} lines, within the {BUDGET}-line budget: remove its row"
            )),
            None if lines > BUDGET => problems.push(format!(
                "{path}: {lines} lines, over the {BUDGET}-line budget: split it by concern"
            )),
            _ => {}
        }
    }
    for (path, _) in OVER_BUDGET {
        if !files.iter().any(|f| f == path) {
            problems.push(format!("{path}: gone: remove its row"));
        }
    }
    finish("file-size", files.len(), problems)
}

pub fn finish(gate: &str, checked: usize, problems: Vec<String>) -> Result<(), String> {
    if problems.is_empty() {
        println!("{gate}: {checked} files, ok");
        Ok(())
    } else {
        for p in &problems {
            eprintln!("  {p}");
        }
        Err(format!("{} problem(s)", problems.len()))
    }
}
