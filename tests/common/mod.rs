//! Assets built in code, shared by the integration tests.
#![allow(dead_code)]

use gltf_kit::*;
use serde_json::json;

/// A flat grid of `side * side` quads with normals and texture coordinates.
pub fn grid(asset: &mut Asset, side: u32, name: &str) -> Index<Mesh> {
    let (mut positions, mut normals, mut uvs, mut indices) = (vec![], vec![], vec![], vec![]);
    let step = 1.0 / side as f32;
    for y in 0..=side {
        for x in 0..=side {
            let (u, v) = (x as f32 * step, y as f32 * step);
            positions.push([u, (u * 6.0).sin() * 0.1, v]);
            normals.push([0.0f32, 1.0, 0.0]);
            uvs.push([u, v]);
        }
    }
    for y in 0..side {
        for x in 0..side {
            let a = y * (side + 1) + x;
            let b = a + side + 1;
            indices.extend([a, b, a + 1, a + 1, b, b + 1]);
        }
    }
    let position = asset
        .add_vectors(&positions, Some(ARRAY_BUFFER), true)
        .unwrap();
    let normal = asset
        .add_vectors(&normals, Some(ARRAY_BUFFER), false)
        .unwrap();
    let uv = asset.add_vectors(&uvs, Some(ARRAY_BUFFER), false).unwrap();
    let indices = asset.add_indices(&indices).unwrap();
    asset.document.push(Mesh {
        name: Some(name.to_owned()),
        primitives: vec![Primitive {
            attributes: [
                ("POSITION".to_owned(), position),
                ("NORMAL".to_owned(), normal),
                ("TEXCOORD_0".to_owned(), uv),
            ]
            .into_iter()
            .collect(),
            indices: Some(indices),
            ..Primitive::default()
        }],
        ..Mesh::default()
    })
}

/// A new, empty directory.
pub fn scratch(name: &str) -> std::path::PathBuf {
    let path = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).unwrap();
    path
}

/// One scene with one node per mesh.
pub fn show(asset: &mut Asset, meshes: &[Index<Mesh>]) {
    let nodes = meshes
        .iter()
        .map(|mesh| {
            asset.document.push(Node {
                mesh: Some(*mesh),
                ..Node::default()
            })
        })
        .collect();
    let scene = asset.document.push(Scene {
        nodes,
        ..Scene::default()
    });
    asset.document.scene = Some(scene);
}

pub fn simple() -> Asset {
    let mut asset = Asset::new("test");
    let mesh = grid(&mut asset, 4, "grid");
    show(&mut asset, &[mesh]);
    asset
}

/// A 1x1 PNG.
pub const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0xf8, 0xcf, 0xc0, 0xf0,
    0x1f, 0x00, 0x05, 0x00, 0x01, 0xff, 0x89, 0x99, 0x3d, 0x1d, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45,
    0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
];

/// Two materials, textures, a light, variants, an animated pointer and
/// objects nothing uses: indices of every sort.
pub fn rich() -> Asset {
    let mut asset = Asset::new("test");
    let unused = grid(&mut asset, 2, "unused");
    let used = grid(&mut asset, 3, "used");
    let view = asset.add_view(PNG, None, None);
    for name in ["spare", "albedo"] {
        let image = asset.document.push(Image {
            name: Some(name.into()),
            mime_type: Some("image/png".into()),
            buffer_view: Some(view),
            ..Image::default()
        });
        asset.document.push(Texture {
            source: Some(image),
            ..Texture::default()
        });
    }
    for name in ["spare", "paint", "gold"] {
        asset.document.push(Material {
            name: Some(name.into()),
            ..Material::default()
        });
    }
    let paint = &mut asset.document.materials[1];
    paint.extensions.insert(
        "KHR_materials_clearcoat".into(),
        json!({"clearcoatFactor": 1.0, "clearcoatTexture": {"index": 1}}),
    );
    asset.document.extensions.insert(
        "KHR_materials_variants".into(),
        json!({"variants": [{"name": "plain"}, {"name": "gold"}]}),
    );
    let primitive = &mut asset.document[used].primitives[0];
    primitive.material = Some(Index::new(1));
    primitive.extensions.insert(
        "KHR_materials_variants".into(),
        json!({"mappings": [{"material": 2, "variants": [1]}]}),
    );
    asset.document.extensions.insert(
        "KHR_lights_punctual".into(),
        json!({"lights": [{"type": "point"}]}),
    );
    asset.document.push(Node {
        name: Some("unused".into()),
        mesh: Some(unused),
        ..Node::default()
    });
    show(&mut asset, &[used]);
    asset.document.nodes[1]
        .extensions
        .insert("KHR_lights_punctual".into(), json!({"light": 0}));
    let input = asset.add_vectors(&[[0.0f32], [1.0]], None, true).unwrap();
    let output = asset
        .add_vectors(&[[0.0f32, 0.0, 0.0], [0.0, 2.0, 0.0]], None, false)
        .unwrap();
    let mut target = ChannelTarget {
        path: "pointer".into(),
        ..ChannelTarget::default()
    };
    target.extensions.insert(
        "KHR_animation_pointer".into(),
        json!({"pointer": "/nodes/1/translation"}),
    );
    asset.document.push(Animation {
        channels: vec![Channel {
            sampler: 0,
            target,
            ..Channel::default()
        }],
        samplers: vec![AnimationSampler {
            input,
            output,
            ..AnimationSampler::default()
        }],
        ..Animation::default()
    });
    for name in [
        "KHR_materials_clearcoat",
        "KHR_materials_variants",
        "KHR_lights_punctual",
        "KHR_animation_pointer",
    ] {
        asset.document.use_extension(name, false);
    }
    asset
}
