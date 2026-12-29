//! Loading, saving and what must survive both.

mod common;

use common::*;
use gltf_kit::*;
use serde_json::{json, Value};

#[test]
fn unknown_content_survives_a_round_trip() {
    let json = json!({
        "asset": {"version": "2.0", "studio": "kept"},
        "extensionsUsed": ["ACME_rig"],
        "extensions": {"ACME_rig": {"bones": [3, 1], "deep": {"a": [null, true, "x"]}}},
        "futureArray": [{"x": 1}],
        "nodes": [{"name": "n", "extras": {"tag": [1, 2.5]}, "mystery": -4}],
        "materials": [{"alphaCutoff": 0.5, "normalTexture": {"index": 0, "scale": 2, "odd": "o"}}],
        "textures": [{}],
        "accessors": [{"componentType": 5126, "count": 3.0, "type": "VEC3", "byteOffset": 0}],
    });
    let asset = Asset::from_slice(json.to_string().as_bytes()).unwrap();
    let glb = asset.to_glb().unwrap();
    let back = Asset::from_slice(&glb).unwrap();
    assert_eq!(back, asset);
    let written: Value = serde_json::to_value(&back.document).unwrap();
    let mut expected = json;
    // Only the spelling of numbers changes: 3.0 is an integer, 2 a float.
    expected["accessors"][0]["count"] = 3.into();
    expected["materials"][0]["normalTexture"]["scale"] = 2.0.into();
    assert_eq!(written, expected);
}

#[test]
fn extra_glb_chunks_are_kept() {
    let mut asset = simple();
    asset.extra_chunks.push((0x1234_5678, vec![1, 2, 3, 4]));
    let back = Asset::from_slice(&asset.to_glb().unwrap()).unwrap();
    assert_eq!(back.extra_chunks, asset.extra_chunks);
}

#[test]
fn gltf_with_files_becomes_glb_and_back() {
    let directory = scratch("files");
    let mut asset = rich();
    asset.extract_images("textures").unwrap();
    assert_eq!(asset.files.len(), 2);
    asset.save(directory.join("model.gltf")).unwrap();
    assert!(directory.join("model.bin").exists());
    assert!(directory.join("textures/albedo.png").exists());

    let loaded = Asset::open(directory.join("model.gltf")).unwrap();
    let glb = Asset::from_slice(&loaded.to_glb().unwrap()).unwrap();
    assert!(glb.files.is_empty());
    for index in 0..2 {
        assert_eq!(&*glb.image_bytes(Index::new(index)).unwrap(), PNG);
    }
    for index in 0..asset.document.accessors.len() as u32 {
        assert_eq!(
            glb.packed(Index::new(index)).unwrap(),
            asset.packed(Index::new(index)).unwrap()
        );
    }
}

#[test]
fn files_outside_the_directory_are_refused() {
    let directory = scratch("escape");
    std::fs::create_dir(directory.join("model")).unwrap();
    std::fs::write(directory.join("secret.bin"), [7; 4]).unwrap();
    let load = |uri: &str, files: &dyn Resolver| {
        let json = json!({"asset": {"version": "2.0"}, "buffers": [{"uri": uri, "byteLength": 4}]});
        Asset::from_slice_with(json.to_string().as_bytes(), files, Limits::default())
    };
    let inside = Directory::new(directory.join("model"));
    let absolute = directory.join("secret.bin").display().to_string();
    for uri in [
        "../secret.bin",
        "%2e%2e/secret.bin",
        "a/../../secret.bin",
        "..\\secret.bin",
        &absolute,
        "file:///etc/hostname",
        "http://example.com/x.bin",
    ] {
        assert!(
            matches!(load(uri, &inside), Err(Error::Uri(..))),
            "{uri} was not refused"
        );
    }
    let wider = Directory::new(directory.join("model")).with_root(&directory);
    assert_eq!(load("../secret.bin", &wider).unwrap().buffers[0], [7; 4]);
}

#[test]
fn writing_never_leaves_the_output_directory() {
    let mut asset = simple();
    asset.document.buffers[0].uri = Some("../escape.bin".into());
    assert!(matches!(asset.to_gltf("x"), Err(Error::Uri(..))));
}

#[test]
fn a_missing_image_does_not_fail_the_load() {
    let json = json!({"asset": {"version": "2.0"}, "images": [{"uri": "gone.png"}]});
    let asset = Asset::from_slice(json.to_string().as_bytes()).unwrap();
    assert!(asset.missing_files.contains_key("gone.png"));
    let report = asset.validate();
    assert!(report.issues.iter().any(|issue| issue.code == "IO_ERROR"));
}

#[test]
fn every_truncation_of_a_glb_is_an_error() {
    let glb = simple().to_glb().unwrap();
    for length in (0..glb.len()).step_by(7) {
        assert!(Asset::from_slice(&glb[..length]).is_err(), "{length} bytes");
    }
}

#[test]
fn huge_accessors_hit_the_limit_instead_of_the_allocator() {
    let json = json!({
        "asset": {"version": "2.0"},
        "accessors": [{"componentType": 5126, "count": 4_000_000_000_000u64, "type": "MAT4"}],
    });
    let asset = Asset::from_slice(json.to_string().as_bytes()).unwrap();
    assert!(matches!(asset.packed(Index::new(0)), Err(Error::Limit(_))));
}

#[test]
fn a_bare_file_name_finds_its_files() {
    let directory = scratch("bare");
    simple().save(directory.join("model.gltf")).unwrap();
    // No other test in this file depends on the current directory.
    std::env::set_current_dir(&directory).unwrap();
    Asset::open("model.gltf").unwrap();
    let parent = Directory::new("").with_root("..");
    parent
        .read("../bare/model.bin", &Limits::default())
        .unwrap();
}

#[test]
fn saving_leaves_the_files_of_other_models_alone() {
    let directory = scratch("copies");
    let path = |name: &str| directory.join(name);
    rich().save(path("first.gltf")).unwrap();
    let first = Asset::open(path("first.gltf")).unwrap();
    let mut second = first.clone();
    second.prune().unwrap();
    // The buffer still has the URI `first.bin`.
    second.save(path("second.gltf")).unwrap();
    assert_eq!(Asset::open(path("first.gltf")).unwrap(), first);
    let back = Asset::open(path("second.gltf")).unwrap();
    assert_eq!(back.buffers, second.buffers);
    // Saving again replaces the files of the model itself.
    let count = || std::fs::read_dir(&directory).unwrap().count();
    let before = count();
    simple().save(path("second.gltf")).unwrap();
    back.save(path("second.gltf")).unwrap();
    assert_eq!(count(), before + 1);
}

#[test]
fn buffers_with_one_uri_can_change_separately() {
    let mut asset = simple();
    asset.document.push(Buffer::default());
    asset.buffers.push(vec![7; 8]);
    for buffer in &mut asset.document.buffers {
        buffer.uri = Some("data.bin".into());
    }
    let written = asset.to_gltf("model").unwrap();
    let names: Vec<&str> = written
        .files
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(names, ["data.bin", "data-1.bin"]);
    let document: Value = serde_json::from_slice(&written.json).unwrap();
    assert_eq!(document["buffers"][1]["uri"], "data-1.bin");
}

#[test]
fn bytes_an_unknown_extension_locates_do_not_move() {
    let mut asset = simple();
    asset.document.push(Buffer {
        byte_length: 4,
        ..Buffer::default()
    });
    asset.buffers.push(vec![1, 2, 3, 4]);
    let payload = json!({"buffer": 1, "byteOffset": 0});
    asset.document.buffer_views[0]
        .extensions
        .insert("ACME_compression".into(), payload);
    let before = asset.clone();
    assert!(matches!(asset.to_glb(), Err(Error::UnknownExtensions(_))));
    asset.compact().unwrap();
    assert_eq!(asset, before);
}

#[test]
fn images_of_one_file_are_embedded_once() {
    let mut asset = Asset::new("test");
    for _ in 0..20 {
        asset.document.push(Image {
            uri: Some("skin.png".into()),
            ..Image::default()
        });
    }
    asset.files.insert("skin.png".into(), PNG.to_vec());
    asset.embed_images().unwrap();
    assert_eq!(asset.document.buffer_views.len(), 1);
    assert_eq!(&*asset.image_bytes(Index::new(19)).unwrap(), PNG);
}

#[test]
fn a_failed_join_keeps_the_data() {
    let mut asset = simple();
    asset.document.push(Buffer::default());
    asset.buffers.push(vec![0; 4]);
    // A view of a missing buffer, and one that would reach into the next.
    for (buffer, length) in [(9, 4), (0, 1 << 20)] {
        let view = &mut asset.document.buffer_views[0];
        view.buffer = Index::new(buffer);
        view.byte_length = length;
        let before = asset.clone();
        assert!(asset.join_buffers().is_err());
        assert_eq!(asset, before);
    }
}

#[test]
fn a_dropped_fallback_makes_the_compression_required() {
    let mut asset = simple();
    asset.compress(&CompressOptions::default()).unwrap();
    asset.document.extensions_required.clear();
    asset.document.buffers[1].uri = Some("fallback.bin".into());
    let back = Asset::from_slice(&asset.to_glb().unwrap()).unwrap();
    assert_eq!(back.document.buffers[1].uri, None);
    let required = &back.document.extensions_required;
    assert_eq!(*required, ["EXT_meshopt_compression"]);

    // The same beside a `.gltf`, unless the copy is there already.
    let dir = scratch("fallback");
    asset.save(dir.join("a.gltf")).unwrap();
    let moved = Asset::open(dir.join("a.gltf")).unwrap();
    assert_eq!(moved.document.buffers[1].uri, None);
    assert_eq!(moved.document.extensions_required, *required);
    let json = serde_json::to_vec(&asset.document).unwrap();
    std::fs::write(dir.join("b.gltf"), json).unwrap();
    std::fs::write(dir.join("fallback.bin"), b"copy").unwrap();
    asset.save(dir.join("b.gltf")).unwrap();
    let kept = Asset::open(dir.join("b.gltf")).unwrap();
    let uri = kept.document.buffers[1].uri.as_deref();
    assert_eq!(uri, Some("fallback.bin"));
    std::fs::remove_dir_all(&dir).unwrap();
}
