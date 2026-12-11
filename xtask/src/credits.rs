//! Every bundled asset says where it came from. An ISF shader carries a
//! non-empty `CREDIT` in its header; a font sits beside its licence. The
//! shaders below arrived without one: the list may only shrink, so a new
//! shader must be credited.

use std::path::Path;

/// Folders of bundled ISF shaders (test fixtures are not bundled).
const SHADER_DIRS: &[&str] = &["crates/rustjay-isf/shaders", "examples/isf-example/shaders"];

/// Shaders without a `CREDIT` when the gate arrived. Add one (from the
/// shader's source) and remove its row; never add a row.
const UNCREDITED: &[&str] = &[
    "crates/rustjay-isf/shaders/Melty Boi.fs",
    "crates/rustjay-isf/shaders/Neon psy.fs",
    "crates/rustjay-isf/shaders/Pegasus Galaxy.fs",
    "crates/rustjay-isf/shaders/gpt-cosmic-wave.fs",
    "crates/rustjay-isf/shaders/grigM_gs61327.fs",
    "examples/isf-example/shaders/Melty Boi.fs",
    "examples/isf-example/shaders/Neon psy.fs",
    "examples/isf-example/shaders/Pegasus Galaxy.fs",
    "examples/isf-example/shaders/gpt-cosmic-wave.fs",
    "examples/isf-example/shaders/grigM_gs61327.fs",
];

/// Licence file names that cover the fonts in their folder.
const FONT_LICENCES: &[&str] = &["OFL.txt", "LICENSE", "LICENSE.txt"];

pub fn check(root: &Path) -> Result<(), String> {
    let mut problems = Vec::new();
    let mut checked = 0;
    let shaders: Vec<String> = SHADER_DIRS
        .iter()
        .map(|d| crate::tracked(root, &[&format!("{d}/*.fs")]))
        .collect::<Result<Vec<_>, _>>()?
        .concat();
    for path in &shaders {
        checked += 1;
        let text = std::fs::read_to_string(root.join(path)).unwrap_or_default();
        let listed = UNCREDITED.contains(&path.as_str());
        match (credit(&text).is_some(), listed) {
            (false, false) => problems.push(format!(
                "{path}: no CREDIT in its ISF header: say who made it (and its licence)"
            )),
            (true, true) => problems.push(format!("{path}: credited now: remove its row")),
            _ => {}
        }
    }
    for path in UNCREDITED {
        if !shaders.iter().any(|s| s == path) {
            problems.push(format!("{path}: gone: remove its row"));
        }
    }
    for font in crate::tracked(root, &["*.ttf", "*.otf"])? {
        checked += 1;
        let dir = Path::new(&font).parent().unwrap_or(Path::new(""));
        let covered = std::fs::read_dir(root.join(dir))
            .map(|entries| {
                entries.flatten().any(|e| {
                    let name = e.file_name().to_string_lossy().into_owned();
                    FONT_LICENCES.contains(&name.as_str()) || name.ends_with("-OFL.txt")
                })
            })
            .unwrap_or(false);
        if !covered {
            problems.push(format!(
                "{font}: no licence file beside it ({})",
                FONT_LICENCES.join(", ")
            ));
        }
    }
    crate::file_size::finish("credits", checked, problems)
}

/// The ISF header's `CREDIT`, if it has a non-empty one.
fn credit(text: &str) -> Option<&str> {
    let header = text.split("*/").next()?;
    let at = header.find("\"CREDIT\"")?;
    let rest = header[at + "\"CREDIT\"".len()..]
        .trim_start()
        .strip_prefix(':')?
        .trim_start();
    let value = rest.strip_prefix('"')?;
    let value = &value[..value.find('"')?];
    (!value.trim().is_empty()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::credit;

    #[test]
    fn reads_the_credit_from_an_isf_header() {
        assert_eq!(
            credit("/*{ \"CREDIT\" : \"by X\", \"ISFVSN\": \"2\" }*/ void main(){}"),
            Some("by X")
        );
        assert_eq!(credit("/*{ \"CREDIT\": \"  \" }*/"), None);
        assert_eq!(
            credit("/*{ \"DESCRIPTION\": \"x\" }*/ // \"CREDIT\": \"y\""),
            None
        );
    }
}
