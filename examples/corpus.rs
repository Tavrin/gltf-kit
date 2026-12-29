//! Loads every glTF file below a directory and checks that nothing is lost.
//!
//! `cargo run --release --example corpus -- DIR [REPORT.json]`
//!
//! For each file: the JSON written back equals the JSON read, a GLB made from
//! it holds the same accessors and images, compressed geometry decodes, and
//! pruning, thinning, instancing, joining and compressing keep the file valid.
//! The report lists validation codes per file, for comparison with the
//! Khronos validator.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use gltf_kit::{Asset, CompressOptions, Error, Index, JoinOptions, Result as KitResult, Severity};
use serde_json::{json, Value};

fn collect(directory: &Path, files: &mut Vec<PathBuf>) -> std::io::Result<()> {
    for entry in std::fs::read_dir(directory)? {
        let path = entry?.path();
        if path.is_dir() {
            collect(&path, files)?;
        } else if path.extension().is_some_and(|e| e == "gltf" || e == "glb") {
            files.push(path);
        }
    }
    Ok(())
}

/// Numbers by value, without nulls, empty arrays and empty `extensions`,
/// which carry no meaning.
fn canonical(value: Value) -> Value {
    match value {
        Value::Number(number) => number.as_f64().map_or(Value::Null, Value::from),
        Value::Array(items) => items.into_iter().map(canonical).collect(),
        Value::Object(items) => items
            .into_iter()
            .filter(|(k, v)| {
                let empty = v.as_array().is_some_and(Vec::is_empty)
                    || k == "extensions" && v.as_object().is_some_and(|o| o.is_empty());
                !v.is_null() && !empty
            })
            .map(|(k, v)| (k, canonical(v)))
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .collect(),
        other => other,
    }
}

fn source_json(bytes: &[u8]) -> Result<Value, serde_json::Error> {
    let json = if bytes.starts_with(b"glTF") {
        let length = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
        &bytes[20..20 + length]
    } else {
        bytes
    };
    serde_json::from_slice(json)
}

fn same_data(a: &Asset, b: &Asset) -> Result<(), String> {
    for index in 0..a.document.accessors.len() as u32 {
        let index = Index::new(index);
        match (a.packed(index), b.packed(index)) {
            (Ok(a), Ok(b)) if a == b => {}
            (Err(_), Err(_)) => {}
            _ => return Err(format!("accessor {} changed", index.raw())),
        }
    }
    for index in 0..a.document.images.len() as u32 {
        let index = Index::new(index);
        match (a.image_bytes(index), b.image_bytes(index)) {
            (Ok(a), Ok(b)) if a == b => {}
            (Err(_), Err(_)) => {}
            _ => return Err(format!("image {} changed", index.raw())),
        }
    }
    Ok(())
}

fn new_errors(before: &Asset, after: &Asset) -> Option<String> {
    let known: Vec<_> = before.validate().issues.iter().map(|i| i.code).collect();
    let report = after.validate();
    report
        .issues
        .iter()
        .find(|issue| issue.severity == Severity::Error && !known.contains(&issue.code))
        .map(ToString::to_string)
}

/// An operation that says how much it changed.
type Step = fn(&mut Asset) -> KitResult<usize>;

fn check(path: &Path) -> Result<Vec<String>, String> {
    let text = |error: Error| error.to_string();
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let asset = Asset::open(path).map_err(text)?;
    let read = canonical(source_json(&bytes).map_err(|e| e.to_string())?);
    let written = serde_json::to_value(&asset.document).map_err(|e| e.to_string())?;
    if read != canonical(written) {
        return Err("the JSON changed".into());
    }
    let codes = asset
        .validate()
        .issues
        .iter()
        .map(|issue| format!("{:?} {} {}", issue.severity, issue.code, issue.pointer))
        .collect();
    let back = Asset::from_slice(&asset.to_glb().map_err(text)?).map_err(text)?;
    same_data(&asset, &back)?;

    let mut plain = asset.clone();
    plain.decompress().map_err(text)?;
    for index in 0..plain.document.accessors.len() as u32 {
        plain.packed(Index::new(index)).map_err(text)?;
    }
    let mut small = plain.clone();
    match small.prune() {
        Ok(_) | Err(Error::UnknownExtensions(_)) => {}
        Err(error) => return Err(format!("prune: {error}")),
    }
    if let Some(issue) = new_errors(&plain, &small) {
        return Err(format!("after prune: {issue}"));
    }
    let mut fewer = plain.clone();
    let steps: [(&str, Step); 4] = [
        ("thin_animations", |asset| asset.thin_animations(1e-5)),
        ("drop_unused_attributes", Asset::drop_unused_attributes),
        ("instance_meshes", |asset| asset.instance_meshes(4)),
        ("join_meshes", |asset| {
            asset.join_meshes(&JoinOptions::default())
        }),
    ];
    for (name, step) in steps {
        match step(&mut fewer) {
            Ok(_) | Err(Error::UnknownExtensions(_)) => {}
            Err(error) => return Err(format!("{name}: {error}")),
        }
        if let Some(issue) = new_errors(&plain, &fewer) {
            return Err(format!("after {name}: {issue}"));
        }
    }
    let lossless = CompressOptions { float_bits: None };
    small.compress(&lossless).map_err(text)?;
    let mut back = Asset::from_slice(&small.to_glb().map_err(text)?).map_err(text)?;
    back.decompress().map_err(text)?;
    if let Some(issue) = new_errors(&plain, &back) {
        return Err(format!("after compress: {issue}"));
    }
    Ok(codes)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut arguments = std::env::args().skip(1);
    let directory = arguments.next().ok_or("usage: corpus DIR [REPORT.json]")?;
    let mut files = Vec::new();
    collect(Path::new(&directory), &mut files)?;
    files.sort();
    let next = AtomicUsize::new(0);
    let results = Mutex::new(BTreeMap::new());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                while let Some(path) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let result = check(path);
                    let name = path.strip_prefix(&directory).unwrap_or(path);
                    if let Ok(mut results) = results.lock() {
                        results.insert(name.display().to_string(), result);
                    }
                }
            });
        }
    });
    let results = results.into_inner().map_err(|_| "a worker failed")?;
    let mut failed = 0;
    let mut report = serde_json::Map::new();
    for (name, result) in results {
        report.insert(
            name.clone(),
            match result {
                Ok(codes) => json!(codes),
                Err(error) => {
                    failed += 1;
                    println!("FAILED {name}: {error}");
                    json!({ "failed": error })
                }
            },
        );
    }
    println!("{} files, {failed} failed", files.len());
    if let Some(path) = arguments.next() {
        std::fs::write(path, serde_json::to_vec_pretty(&report)?)?;
    }
    std::process::exit(i32::from(failed > 0));
}
