//! Standalone WGSL shaders parse and validate (naga, as wgpu would). Shaders
//! assembled at run time from parts are not listed.

use std::path::Path;

const SHADERS: &[&str] = &[
    "examples/waaaves/src/shaders/block_a.wgsl",
    "examples/waaaves/src/shaders/block_b.wgsl",
    "examples/waaaves/src/shaders/block_c.wgsl",
];

pub fn check(root: &Path) -> Result<(), String> {
    let mut problems = Vec::new();
    for path in SHADERS {
        let source = match std::fs::read_to_string(root.join(path)) {
            Ok(s) => s,
            Err(e) => {
                problems.push(format!("{path}: {e}"));
                continue;
            }
        };
        let module = match naga::front::wgsl::parse_str(&source) {
            Ok(m) => m,
            Err(e) => {
                problems.push(format!("{path}: {}", e.emit_to_string(&source)));
                continue;
            }
        };
        let mut validator = naga::valid::Validator::new(
            naga::valid::ValidationFlags::all(),
            naga::valid::Capabilities::all(),
        );
        if let Err(e) = validator.validate(&module) {
            problems.push(format!("{path}: {}", e.emit_to_string(&source)));
        }
    }
    crate::file_size::finish("wgsl", SHADERS.len(), problems)
}
