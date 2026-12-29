//! Prints what is wrong with glTF files: `validate [--json] FILE...`
//!
//! With `--json`, one line per file: `{"file": ..., "issues": [...]}`.

use std::path::Path;

use gltf_kit::{validate_slice, Directory, Limits};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments: Vec<String> = std::env::args().skip(1).collect();
    let json = arguments.first().is_some_and(|first| first == "--json");
    if json {
        arguments.remove(0);
    }
    let mut valid = true;
    for path in &arguments {
        let bytes = std::fs::read(path)?;
        let base = Path::new(path).parent().unwrap_or(Path::new(""));
        let report = validate_slice(&bytes, &Directory::new(base), Limits::default());
        valid &= report.is_valid();
        if json {
            println!(
                "{}",
                serde_json::json!({"file": path, "issues": report.issues})
            );
        } else {
            println!(
                "{path}: {}",
                if report.is_valid() {
                    "valid"
                } else {
                    "INVALID"
                }
            );
            for issue in &report.issues {
                println!("  {issue}");
            }
        }
    }
    std::process::exit(i32::from(!valid));
}
