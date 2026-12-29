//! Reading and writing accessor data.

mod common;

use common::*;
use gltf_kit::*;
use serde_json::json;

#[test]
fn strides_sparse_values_and_normalization() {
    let mut asset = Asset::new("test");
    // Two interleaved attributes: 3 x i8 normalized (padded) and u16.
    let bytes = [127u8, 0, 129, 0, 1, 0, 9, 9, 128, 64, 0, 0, 2, 0, 9, 9];
    let view = asset.add_view(&bytes, Some(8), Some(ARRAY_BUFFER));
    let normals = asset.document.push(Accessor {
        buffer_view: Some(view),
        component_type: Component::I8.gl(),
        normalized: Some(true),
        count: 2,
        kind: "VEC3".into(),
        ..Accessor::default()
    });
    let ids = asset.document.push(Accessor {
        buffer_view: Some(view),
        byte_offset: Some(4),
        component_type: Component::U16.gl(),
        count: 2,
        kind: "SCALAR".into(),
        ..Accessor::default()
    });
    let values = asset.read_vectors::<3>(normals).unwrap();
    assert_eq!(values[0], [1.0, 0.0, -1.0]);
    assert_eq!(values[1], [-1.0, 64.0 / 127.0, 0.0]);
    assert_eq!(asset.read_integers(ids).unwrap(), [1, 2]);

    let indices = asset.add_view(&[1u8], None, None);
    let replacement = asset.add_view(&5.0f32.to_le_bytes(), None, None);
    let sparse = asset.document.push(Accessor {
        component_type: Component::F32.gl(),
        count: 3,
        kind: "SCALAR".into(),
        sparse: Some(Sparse {
            count: 1,
            indices: SparseIndices {
                buffer_view: indices,
                component_type: Component::U8.gl(),
                ..SparseIndices::default()
            },
            values: SparseValues {
                buffer_view: replacement,
                ..SparseValues::default()
            },
            ..Sparse::default()
        }),
        ..Accessor::default()
    });
    assert_eq!(asset.read_floats(sparse).unwrap(), [0.0, 5.0, 0.0]);
}

#[test]
fn small_matrices_have_padded_columns() {
    let mut asset = Asset::new("test");
    let view = asset.add_view(&[1, 2, 0, 0, 3, 4, 0, 0], None, None);
    let matrix = asset.document.push(Accessor {
        buffer_view: Some(view),
        component_type: Component::U8.gl(),
        count: 1,
        kind: "MAT2".into(),
        ..Accessor::default()
    });
    assert_eq!(asset.read_floats(matrix).unwrap(), [1.0, 2.0, 3.0, 4.0]);
}

#[test]
fn strips_and_fans_keep_their_winding() {
    let mut asset = Asset::new("test");
    let positions = asset
        .add_vectors(&[[0.0f32; 3]; 5], Some(ARRAY_BUFFER), true)
        .unwrap();
    let mut primitive = Primitive {
        attributes: [("POSITION".to_owned(), positions)].into_iter().collect(),
        mode: Some(Topology::TriangleStrip as u32),
        ..Primitive::default()
    };
    let strip = asset.read_triangles(&primitive).unwrap().unwrap();
    assert_eq!(strip, [0, 1, 2, 1, 3, 2, 2, 3, 4]);
    primitive.mode = Some(Topology::TriangleFan as u32);
    let fan = asset.read_triangles(&primitive).unwrap().unwrap();
    assert_eq!(fan, [1, 2, 0, 2, 3, 0, 3, 4, 0]);
    primitive.mode = Some(Topology::Lines as u32);
    assert_eq!(asset.read_triangles(&primitive).unwrap(), None);
}

#[test]
fn indices_avoid_the_restart_value() {
    let mut asset = Asset::new("test");
    let small = asset.add_indices(&[0, 1, 65534]).unwrap();
    let large = asset.add_indices(&[0, 1, 65535]).unwrap();
    assert_eq!(asset.format(small).unwrap().component, Component::U16);
    assert_eq!(asset.format(large).unwrap().component, Component::U32);
    assert_eq!(asset.read_integers(large).unwrap(), [0, 1, 65535]);
}

#[test]
fn compression_round_trips_exactly_without_rounding() {
    let asset = simple();
    let mut small = asset.clone();
    small
        .compress(&CompressOptions { float_bits: None })
        .unwrap();
    assert!(small.is_compressed());
    assert!(small.validate().is_valid(), "{:?}", small.validate());
    let mut back = Asset::from_slice(&small.to_glb().unwrap()).unwrap();
    back.decompress().unwrap();
    assert!(back.document.extensions_used.is_empty());
    for index in 0..3 {
        let index = Index::new(index);
        assert_eq!(back.packed(index).unwrap(), asset.packed(index).unwrap());
    }
    // The codec may rotate the corners of a triangle, never reorder them.
    let turned = |indices: Vec<u32>| -> Vec<[u32; 3]> {
        indices
            .as_chunks::<3>()
            .0
            .iter()
            .map(|t| {
                let first = (0..3).min_by_key(|i| t[*i]).unwrap();
                [t[first], t[(first + 1) % 3], t[(first + 2) % 3]]
            })
            .collect()
    };
    let index = Index::new(3);
    assert_eq!(
        turned(back.read_integers(index).unwrap()),
        turned(asset.read_integers(index).unwrap())
    );
}

#[test]
fn compressed_meshes_share_a_view_for_each_kind_of_data() {
    let mut asset = Asset::new("test");
    let meshes: Vec<_> = (2..12).map(|n| grid(&mut asset, n, "part")).collect();
    show(&mut asset, &meshes);
    let mut small = asset.clone();
    small
        .compress(&CompressOptions { float_bits: None })
        .unwrap();
    assert!(small.validate().is_valid(), "{:?}", small.validate());
    // Positions, normals, texture coordinates and indices.
    assert_eq!(small.document.buffer_views.len(), 4);
    let mut back = Asset::from_slice(&small.to_glb().unwrap()).unwrap();
    back.decompress().unwrap();
    for mesh in &back.document.meshes {
        for accessor in mesh.primitives[0].attributes.values() {
            assert_eq!(
                back.packed(*accessor).unwrap(),
                asset.packed(*accessor).unwrap()
            );
        }
    }
}

/// Adds values as a vertex attribute of the only mesh.
fn attribute<const N: usize>(
    asset: &mut Asset,
    semantic: &str,
    values: &[[f32; N]],
) -> Index<Accessor> {
    let accessor = asset
        .add_vectors(values, Some(ARRAY_BUFFER), semantic == "POSITION")
        .unwrap();
    asset.document.meshes[0].primitives[0]
        .attributes
        .insert(semantic.into(), accessor);
    accessor
}

#[test]
fn rounding_stays_within_the_promised_error() {
    for top in [1.0f32, 1.000_1, 1.5, 3.0e30] {
        let values: Vec<[f32; 3]> = (0..4096)
            .map(|i| i as f32 / 4095.0)
            .map(|t| [top * t, -top * t * 0.77, top * (t * 37.0).sin()])
            .collect();
        for bits in [1, 2, 8, 15, 24] {
            let mut asset = simple();
            let accessor = attribute(&mut asset, "TEXCOORD_1", &values);
            asset
                .compress(&CompressOptions {
                    float_bits: Some(bits),
                })
                .unwrap();
            asset.decompress().unwrap();
            let after = asset.read_vectors::<3>(accessor).unwrap();
            let limit = f64::from(top) * 0.5f64.powi(bits as i32 - 1);
            for (a, b) in values.iter().flatten().zip(after.iter().flatten()) {
                let error = (f64::from(*a) - f64::from(*b)).abs();
                assert!(error <= limit, "{bits} bits: {a} became {b}");
            }
        }
    }
}

#[test]
fn rounding_spares_weights_identifiers_and_missing_values() {
    let mut asset = simple();
    let weights: Vec<[f32; 4]> = (0..25)
        .map(|i| 0.1 + 0.017 * i as f32)
        .map(|a| [a, 0.3, 0.05, 1.0 - a - 0.3 - 0.05])
        .collect();
    let identifiers: Vec<[f32; 1]> = (0..25).map(|i| [1_000_001.0 + i as f32]).collect();
    let exact = [
        attribute(&mut asset, "WEIGHTS_0", &weights),
        attribute(&mut asset, "_FEATURE_ID_0", &identifiers),
        attribute(&mut asset, "TEXCOORD_1", &[[f32::NAN, 0.123_456_79]; 25]),
    ];
    let before = asset.clone();
    asset.compress(&CompressOptions::default()).unwrap();
    asset.decompress().unwrap();
    for accessor in exact {
        assert_eq!(
            asset.packed(accessor).unwrap(),
            before.packed(accessor).unwrap()
        );
    }
}

#[test]
fn dequantize_converts_instance_transforms() {
    let mut asset = simple();
    let format = Format {
        component: Component::I16,
        element: Element::Vec4,
        normalized: true,
    };
    let bytes = [0, 0, 0, 0, 0, 0, 0xff, 0x7f];
    let rotation = asset.add_accessor(format, &bytes, None, false).unwrap();
    asset.document.nodes[0].extensions.insert(
        "EXT_mesh_gpu_instancing".into(),
        json!({"attributes": {"ROTATION": rotation.raw()}}),
    );
    asset.dequantize().unwrap();
    let after = asset.read_vectors::<4>(rotation).unwrap();
    assert_eq!(after, [[0.0, 0.0, 0.0, 1.0]]);
    assert_eq!(asset.format(rotation).unwrap().component, Component::F32);
}

#[test]
fn expanding_integers_and_strips_is_limited() {
    let mut asset = Asset::new("test");
    let accessor = asset.document.push(Accessor {
        component_type: 5121,
        count: 1000,
        kind: "SCALAR".into(),
        ..Accessor::default()
    });
    asset.limits.max_decoded_bytes = 3999;
    assert!(matches!(
        asset.read_integers(accessor),
        Err(Error::Limit(_))
    ));
    let strip = Primitive {
        mode: Some(5),
        attributes: [("POSITION".to_owned(), accessor)].into_iter().collect(),
        ..Primitive::default()
    };
    asset.limits.max_decoded_bytes = 11_999;
    assert!(matches!(asset.read_triangles(&strip), Err(Error::Limit(_))));
}

#[test]
fn decompression_corrects_bounds_that_rounding_moved() {
    let mut asset = simple();
    asset
        .compress(&CompressOptions { float_bits: None })
        .unwrap();
    let positions = asset.document.meshes[0].primitives[0].attributes["POSITION"];
    let right = asset.document[positions].min.clone();
    asset.document[positions].min[0] += 0.001;
    let issues = asset.validate().issues;
    assert!(issues.iter().any(|i| i.code == "KIT_COMPRESSED_BOUNDS"));
    asset.decompress().unwrap();
    assert_eq!(asset.document[positions].min, right);
    assert!(asset.validate().is_valid(), "{:?}", asset.validate());
}

#[test]
fn bounds_json_cannot_hold_are_left_out() {
    let mut asset = Asset::new("test");
    let endless = [[f32::INFINITY, 0.0, 1.0], [0.0; 3]];
    let index = asset.add_vectors(&endless, None, true).unwrap();
    asset.update_bounds(index).unwrap();
    let back = Asset::from_slice(&asset.to_glb().unwrap()).unwrap();
    assert_eq!(back.read_vectors::<3>(index).unwrap(), endless);
}

/// Four vertices with 32-bit identifiers from 16777217 on, in steps of 2.
const DRACO: &[u8] = &[
    68, 82, 65, 67, 79, 2, 2, 1, 0, 0, 0, 2, 4, 1, 0, 1, 2, 2, 1, 3, 1, 2, 0, 9, 3, 0, 0, 4, 6, 1,
    0, 1, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 63, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 128, 63, 0, 0, 0, 0, 0, 0, 128, 63, 0, 0, 128, 63, 0, 0, 0, 63, 0, 1, 1, 1, 1, 5, 1,
    16, 11, 1, 48, 3, 0, 80, 130, 1, 0, 0, 1, 7, 0, 0, 1,
];

#[test]
fn draco_leaves_other_users_of_an_accessor_alone() {
    let mut asset = Asset::new("test");
    // The accessors hold the vertices in the opposite order of the stream.
    let points = [[1.0, 1.0, 0.5], [0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0; 3]];
    let positions = asset.add_vectors(&points, None, true).unwrap();
    let identifiers = [16777223u32, 16777221, 16777219, 16777217];
    let bytes: Vec<u8> = identifiers.iter().flat_map(|id| id.to_le_bytes()).collect();
    let format = Format {
        component: Component::U32,
        element: Element::Scalar,
        normalized: false,
    };
    let identifiers = asset.add_accessor(format, &bytes, None, false).unwrap();
    let indices = asset.add_indices(&[3, 2, 1, 1, 2, 0]).unwrap();
    let mut primitive = Primitive {
        indices: Some(indices),
        ..Primitive::default()
    };
    primitive.attributes.insert("POSITION".into(), positions);
    primitive.attributes.insert("_ID".into(), identifiers);
    let plain = primitive.clone();
    let view = asset.add_view(DRACO, None, None);
    primitive.extensions.insert(
        "KHR_draco_mesh_compression".into(),
        json!({"bufferView": view.raw(), "attributes": {"POSITION": 0, "_ID": 1}}),
    );
    asset.document.push(Mesh {
        primitives: vec![primitive, plain],
        ..Mesh::default()
    });
    asset
        .document
        .use_extension("KHR_draco_mesh_compression", false);
    let corners = |asset: &Asset, primitive: usize| -> Vec<([f32; 3], u32)> {
        let primitive = &asset.document.meshes[0].primitives[primitive];
        let positions = asset.read_vectors(primitive.attributes["POSITION"]);
        let identifiers = asset.read_integers(primitive.attributes["_ID"]);
        let (positions, identifiers) = (positions.unwrap(), identifiers.unwrap());
        let indices = asset.read_integers(primitive.indices.unwrap()).unwrap();
        let corner = |index: u32| (positions[index as usize], identifiers[index as usize]);
        indices.into_iter().map(corner).collect()
    };
    let before = corners(&asset, 1);
    asset.decompress().unwrap();
    assert_eq!(corners(&asset, 1), before);
    assert_eq!(corners(&asset, 0), before);
}
