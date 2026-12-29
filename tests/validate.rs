//! One broken file per rule: the validator must name exactly what was broken.

mod common;

use common::*;
use gltf_kit::*;
use serde_json::{json, Value};

/// Error codes after editing the JSON of a valid file.
fn errors(edit: impl FnOnce(&mut Value)) -> Vec<&'static str> {
    let asset = simple();
    let mut json = serde_json::to_value(&asset.document).unwrap();
    edit(&mut json);
    let edited = Asset {
        document: serde_json::from_value(json).unwrap(),
        ..asset
    };
    let mut codes: Vec<_> = edited
        .validate()
        .issues
        .iter()
        .filter(|issue| issue.severity == Severity::Error)
        .map(|issue| issue.code)
        .collect();
    codes.dedup();
    codes
}

#[test]
fn a_sound_file_has_no_errors() {
    assert_eq!(errors(|_| {}), [""; 0]);
    let report = rich().validate();
    assert!(report.is_valid(), "{report:?}");
}

#[test]
fn each_defect_is_named() {
    type Edit = fn(&mut Value);
    let cases: &[(&str, Edit)] = &[
        ("UNRESOLVED_REFERENCE", |j| j["nodes"][0]["mesh"] = 9.into()),
        ("NODE_LOOP", |j| {
            j["nodes"] = json!([{"mesh": 0}, {"children": [2]}, {"children": [1]}]);
        }),
        ("SCENE_NON_ROOT_NODE", |j| {
            j["nodes"] = json!([{"mesh": 0}, {"children": [0]}]);
        }),
        ("ROTATION_NON_UNIT", |j| {
            j["nodes"][0]["rotation"] = json!([0.0, 0.0, 0.0, 0.5]);
        }),
        ("ACCESSOR_TOO_LONG", |j| {
            j["accessors"][0]["count"] = 26.into();
            for accessor in 1..3 {
                j["accessors"][accessor]["count"] = 25.into();
            }
        }),
        ("BUFFER_VIEW_TOO_LONG", |j| {
            j["bufferViews"][3]["byteLength"] = 100_000.into();
        }),
        ("EMPTY_ENTITY", |j| {
            j["meshes"][0]["primitives"][0]["targets"] = json!([{}]);
        }),
        ("UNDEFINED_PROPERTY", |j| {
            j["cameras"] = json!([{"orthographic": {"xmag": 1, "ymag": 1, "zfar": 1, "znear": 0}}]);
        }),
        ("PATTERN_MISMATCH", |j| {
            j["asset"]["minVersion"] = "x".into()
        }),
        ("UNDEFINED_PROPERTY", |j| {
            j["extensionsUsed"] = json!(["KHR_materials_sheen"]);
            let sheen = json!({"KHR_materials_sheen": {"sheenColorTexture": {}}});
            j["materials"] = json!([{"extensions": sheen}]);
        }),
        ("TYPE_MISMATCH", |j| {
            j["extensionsUsed"] = json!(["KHR_lights_punctual"]);
            j["nodes"][0]["extensions"] = json!({"KHR_lights_punctual": {"light": -1}});
        }),
        ("ACCESSOR_MAX_MISMATCH", |j| {
            j["accessors"][0]["max"][0] = 7.into();
        }),
        ("MESH_PRIMITIVE_POSITION_ACCESSOR_WITHOUT_BOUNDS", |j| {
            j["accessors"][0].as_object_mut().unwrap().remove("min");
        }),
        ("ACCESSOR_INDEX_OOB", |j| {
            for accessor in 0..3 {
                j["accessors"][accessor]["count"] = 24.into();
            }
            // Dropping the last row leaves the bounds unchanged.
        }),
        ("MESH_PRIMITIVE_ATTRIBUTES_ACCESSOR_INVALID_FORMAT", |j| {
            j["accessors"][2]["type"] = "VEC3".into();
            j["accessors"][2]["count"] = 1.into();
        }),
        ("UNDECLARED_EXTENSION", |j| {
            j["nodes"][0]["extensions"] = json!({"KHR_node_visibility": {"visible": false}});
        }),
        ("UNSATISFIED_DEPENDENCY", |j| {
            j["extensionsRequired"] = json!(["KHR_texture_transform"]);
        }),
        ("ONE_OF_MISMATCH", |j| {
            j["cameras"] = json!([{"type": "perspective"}]);
        }),
        ("VALUE_NOT_IN_RANGE", |j| {
            j["materials"] = json!([{"pbrMetallicRoughness": {"metallicFactor": 1.5}}]);
        }),
        ("MESH_PRIMITIVE_TOO_FEW_TEXCOORDS", |j| {
            j["images"] = json!([{"uri": "data:image/png;base64,iVBORw0KGgo="}]);
            j["textures"] = json!([{"source": 0}]);
            j["materials"] = json!([{"normalTexture": {"index": 0, "texCoord": 1}}]);
            j["meshes"][0]["primitives"][0]["material"] = 0.into();
        }),
    ];
    for (code, edit) in cases {
        let found = errors(edit);
        assert!(found.contains(code), "expected {code}, got {found:?}");
    }
}

#[test]
fn bad_data_is_found() {
    let codes = |edit: fn(&mut Vec<[f32; 3]>)| {
        let mut asset = simple();
        let normal = asset.document.meshes[0].primitives[0].attributes["NORMAL"];
        let mut values = asset.read_vectors::<3>(normal).unwrap();
        edit(&mut values);
        let new = asset
            .add_vectors(&values, Some(ARRAY_BUFFER), false)
            .unwrap();
        asset.document.meshes[0].primitives[0]
            .attributes
            .insert("NORMAL".into(), new);
        let report = asset.validate();
        report
            .issues
            .into_iter()
            .filter(|issue| issue.severity == Severity::Error)
            .map(|issue| issue.code)
            .collect::<Vec<_>>()
    };
    assert_eq!(codes(|_| {}), [""; 0]);
    assert_eq!(codes(|v| v[3] = [0.0; 3]), ["ACCESSOR_VECTOR3_NON_UNIT"]);
    assert_eq!(codes(|v| v[3][1] = f32::NAN), ["ACCESSOR_INVALID_FLOAT"]);
}

#[test]
fn files_that_cannot_load_still_get_a_report() {
    let check = |bytes: &[u8]| {
        let report = validate_slice(bytes, &NoFiles, Limits::default());
        report.issues[0].code
    };
    assert_eq!(check(b"{"), "INVALID_JSON");
    assert_eq!(check(b"{}"), "UNDEFINED_PROPERTY");
    assert_eq!(
        check(br#"{"asset": {"version": "2.0"}, "nodes": 3}"#),
        "TYPE_MISMATCH"
    );
    let glb = simple().to_glb().unwrap();
    assert_eq!(check(&glb[..40]), "GLB_LENGTH_MISMATCH");
    let mut wrong = glb.clone();
    wrong[4] = 1;
    assert_eq!(check(&wrong), "GLB_INVALID_VERSION");
    assert!(validate_slice(&glb, &NoFiles, Limits::default()).is_valid());
}

#[test]
fn offsets_near_the_end_of_the_number_range_are_reported() {
    let found = errors(|j| {
        j["bufferViews"][0]["byteOffset"] = u64::MAX.into();
        j["accessors"][0]["byteOffset"] = u64::MAX.into();
    });
    assert!(found.contains(&"BUFFER_VIEW_TOO_LONG"), "{found:?}");
}

#[test]
fn avif_headers_are_not_called_damaged() {
    let mut asset = simple();
    let view = asset.add_view(b"\0\0\0\x20ftypavif\0\0\0\0avifmif1", None, None);
    asset.document.push(Image {
        buffer_view: Some(view),
        mime_type: Some("image/avif".into()),
        ..Image::default()
    });
    let report = asset.validate();
    let damaged = |issue: &Issue| issue.code == "IMAGE_DATA_INVALID";
    assert!(!report.issues.iter().any(damaged), "{report:?}");
}

#[test]
fn accessors_without_data_cannot_take_forever() {
    let mut asset = simple();
    asset.limits.max_decoded_bytes = 100_000;
    let accessor = Accessor {
        component_type: 5126,
        count: 1000,
        kind: "VEC3".into(),
        ..Accessor::default()
    };
    asset.document.accessors.extend(vec![accessor; 50]);
    let report = asset.validate();
    assert_eq!(report.issues[0].code, "KIT_ACCESSOR_UNREADABLE");
    assert!(asset.dedup().is_err());
}

#[test]
fn nulls_are_reported_where_loading_drops_them() {
    let node = json!({"name": null, "unknown": null, "extras": {"any": null}});
    let json = json!({"asset": {"version": "2.0"}, "nodes": [node]});
    let bytes = serde_json::to_vec(&json).unwrap();
    let report = validate_slice(&bytes, &NoFiles, Limits::default());
    let nulls = report.issues.iter().filter(|i| i.code == "TYPE_MISMATCH");
    let pointers: Vec<&str> = nulls.map(|issue| issue.pointer.as_str()).collect();
    assert_eq!(pointers, ["/nodes/0/name"]);
}
