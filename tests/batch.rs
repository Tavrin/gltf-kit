//! Joining and instancing: fewer draw calls for the same picture.

mod common;

use common::*;
use gltf_kit::*;
use serde_json::json;

/// Position and normal of every corner in the space of the scene, in an order
/// that does not depend on the hierarchy.
fn corners(asset: &Asset) -> Vec<[f64; 6]> {
    fn walk(asset: &Asset, id: Index<Node>, parent: [f64; 16], found: &mut Vec<Vec<[f64; 6]>>) {
        let node = &asset.document[id];
        let world = multiply(&parent, &node.local_matrix());
        let mut placements = vec![world];
        if let Some(payload) = node.extensions.get("EXT_mesh_gpu_instancing") {
            let read = |name: &str| {
                let index = payload["attributes"][name].as_u64()?;
                Some(asset.read_floats(Index::new(index as u32)).unwrap())
            };
            let (t, r, s) = (read("TRANSLATION"), read("ROTATION"), read("SCALE"));
            let t = t.unwrap();
            let own = (0..t.len() / 3).map(|i| {
                let wide = |v: &[f32]| v.iter().map(|v| f64::from(*v)).collect::<Vec<_>>();
                Node {
                    translation: wide(&t[i * 3..i * 3 + 3]).try_into().ok(),
                    rotation: r
                        .as_ref()
                        .and_then(|r| wide(&r[i * 4..i * 4 + 4]).try_into().ok()),
                    scale: s
                        .as_ref()
                        .and_then(|s| wide(&s[i * 3..i * 3 + 3]).try_into().ok()),
                    ..Node::default()
                }
                .local_matrix()
            });
            placements = own.map(|local| multiply(&world, &local)).collect();
        }
        for primitive in node
            .mesh
            .iter()
            .flat_map(|m| &asset.document[*m].primitives)
        {
            let positions = asset.read_vectors::<3>(primitive.attributes["POSITION"]);
            let normals = asset.read_vectors::<3>(primitive.attributes["NORMAL"]);
            let (positions, normals) = (positions.unwrap(), normals.unwrap());
            let triangles = asset.read_triangles(primitive).unwrap().unwrap();
            for m in &placements {
                let mirrored = determinant(m) < 0.0;
                for t in triangles.as_chunks::<3>().0 {
                    let order = if mirrored { [t[0], t[2], t[1]] } else { *t };
                    let mut triangle: Vec<[f64; 6]> = order
                        .iter()
                        .map(|i| {
                            let [x, y, z] = positions[*i as usize].map(f64::from);
                            // Scales are uniform here, so normals turn like points.
                            let n = normals[*i as usize].map(f64::from);
                            let p: [f64; 3] = std::array::from_fn(|i| {
                                m[i] * x + m[4 + i] * y + m[8 + i] * z + m[12 + i]
                            });
                            let n: [f64; 3] = std::array::from_fn(|i| {
                                m[i] * n[0] + m[4 + i] * n[1] + m[8 + i] * n[2]
                            });
                            let l = n.iter().map(|v| v * v).sum::<f64>().sqrt();
                            [p[0], p[1], p[2], n[0] / l, n[1] / l, n[2] / l]
                        })
                        .collect();
                    // Start each triangle at its smallest corner, keeping the winding.
                    let key = |c: &[f64; 6]| c.map(|v| (v * 1e3).round() as i64);
                    let first = (0..3).min_by_key(|i| key(&triangle[*i])).unwrap();
                    triangle.rotate_left(first);
                    found.push(triangle);
                }
            }
        }
        for child in &node.children {
            walk(asset, *child, world, found);
        }
    }
    let mut found = Vec::new();
    for root in &asset.document.scenes[0].nodes {
        walk(asset, *root, Node::default().local_matrix(), &mut found);
    }
    found.sort_by_key(|triangle| {
        let corners = triangle.iter().flatten();
        corners
            .map(|v| (v * 1e3).round() as i64)
            .collect::<Vec<_>>()
    });
    found.into_iter().flatten().collect()
}

fn multiply(a: &[f64; 16], b: &[f64; 16]) -> [f64; 16] {
    std::array::from_fn(|i| (0..4).map(|k| a[k * 4 + i % 4] * b[i / 4 * 4 + k]).sum())
}

fn determinant(m: &[f64; 16]) -> f64 {
    m[0] * (m[5] * m[10] - m[6] * m[9]) - m[4] * (m[1] * m[10] - m[2] * m[9])
        + m[8] * (m[1] * m[6] - m[2] * m[5])
}

fn assert_same(before: &[[f64; 6]], after: &[[f64; 6]]) {
    assert_eq!(before.len(), after.len());
    for (a, b) in before.iter().zip(after) {
        for (a, b) in a.iter().zip(b) {
            assert!((a - b).abs() < 1e-4, "{a} {b}");
        }
    }
}

fn draws(asset: &Asset) -> usize {
    let meshes = asset.document.nodes.iter().filter_map(|node| node.mesh);
    meshes
        .map(|mesh| asset.document[mesh].primitives.len())
        .sum()
}

/// `count` nodes in two groups, turned, scaled and some mirrored.
fn street(asset: &mut Asset, mesh: impl Fn(usize) -> Index<Mesh>, count: usize) {
    let mut groups = [Vec::new(), Vec::new()];
    for i in 0..count {
        let size = 1.0 + (i % 3) as f64 * 0.5;
        let half = i as f64 * 0.35;
        groups[i % 2].push(asset.document.push(Node {
            mesh: Some(mesh(i)),
            translation: Some([i as f64 * 3.0, 0.5, -(i as f64)]),
            rotation: Some([0.0, half.sin(), 0.0, half.cos()]),
            scale: Some([if i % 4 == 3 { -size } else { size }, size, size]),
            ..Node::default()
        }));
    }
    let nodes = groups
        .into_iter()
        .map(|children| {
            asset.document.push(Node {
                name: Some("group".into()),
                children,
                translation: Some([0.0, 1.0, 100.0]),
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

#[test]
fn joined_meshes_look_the_same() {
    let mut asset = Asset::new("test");
    let meshes: Vec<_> = (0..8).map(|i| grid(&mut asset, 2 + i, "tile")).collect();
    for name in ["stone", "wood"] {
        asset.document.push(Material {
            name: Some(name.into()),
            ..Material::default()
        });
    }
    for (i, mesh) in meshes.iter().enumerate() {
        let material = Index::new(i as u32 / 4 % 2);
        asset.document[*mesh].primitives[0].material = Some(material);
    }
    street(&mut asset, |i| meshes[i], 8);
    let before = corners(&asset);
    let saved = asset.join_meshes(&JoinOptions::default()).unwrap();
    assert_eq!((saved, draws(&asset)), (6, 2));
    // The groups are empty now and gone.
    assert_eq!(asset.document.nodes.len(), 2);
    assert!(asset.validate().is_valid(), "{:?}", asset.validate());
    assert_same(&before, &corners(&asset));
}

#[test]
fn joined_meshes_stay_below_the_vertex_limit() {
    let mut asset = Asset::new("test");
    let mesh = grid(&mut asset, 9, "tile");
    street(&mut asset, |_| mesh, 12);
    let before = corners(&asset);
    let options = JoinOptions {
        max_vertices: 350,
        ..JoinOptions::default()
    };
    // Three tiles of 100 vertices fit.
    assert_eq!(asset.join_meshes(&options).unwrap(), 8);
    assert_eq!(draws(&asset), 4);
    assert_same(&before, &corners(&asset));
    // Copies of large meshes are not made.
    let mut asset = Asset::new("test");
    let mesh = grid(&mut asset, 9, "tile");
    street(&mut asset, |_| mesh, 12);
    let options = JoinOptions {
        max_copied_vertices: 99,
        ..JoinOptions::default()
    };
    assert_eq!(asset.join_meshes(&options).unwrap(), 0);
}

#[test]
fn what_can_move_or_change_is_not_joined() {
    let mut asset = Asset::new("test");
    let meshes: Vec<_> = (0..8).map(|_| grid(&mut asset, 2, "tile")).collect();
    let glass = asset.document.push(Material {
        alpha_mode: Some("BLEND".into()),
        ..Material::default()
    });
    asset.document[meshes[7]].primitives[0].material = Some(glass);
    street(&mut asset, |i| meshes[i], 8);
    // Node 0 is animated, node 1 a joint, node 2 hidden by an extension,
    // node 3 has a name and mesh 4 has extras. 5 and 6 are left.
    let times = asset.add_vectors(&[[0.0f32], [1.0]], None, true).unwrap();
    let values = asset.add_vectors(&[[0.0f32; 3]; 2], None, false).unwrap();
    asset.document.push(Animation {
        samplers: vec![AnimationSampler {
            input: times,
            output: values,
            ..AnimationSampler::default()
        }],
        channels: vec![Channel {
            target: ChannelTarget {
                node: Some(Index::new(0)),
                path: "translation".into(),
                ..ChannelTarget::default()
            },
            ..Channel::default()
        }],
        ..Animation::default()
    });
    asset.document.push(Skin {
        joints: vec![Index::new(1)],
        ..Skin::default()
    });
    asset.document.use_extension("KHR_node_visibility", false);
    asset.document.nodes[2]
        .extensions
        .insert("KHR_node_visibility".into(), json!({"visible": false}));
    asset.document.nodes[3].name = Some("door".into());
    asset.document[meshes[4]].extras = Some(json!({"tag": "x"}));
    let before = corners(&asset);
    let options = JoinOptions {
        keep_named: true,
        ..JoinOptions::default()
    };
    assert_eq!(asset.join_meshes(&options).unwrap(), 1);
    assert_eq!(draws(&asset), 7);
    let nodes = &asset.document.nodes;
    let named = |name| {
        let same = |node: &&Node| node.name.as_deref() == Some(name);
        nodes.iter().filter(same).count()
    };
    assert_eq!((named("door"), named("group")), (1, 2));
    assert_same(&before, &corners(&asset));
}

#[test]
fn instanced_meshes_look_the_same() {
    let mut asset = Asset::new("test");
    let mesh = grid(&mut asset, 3, "chair");
    street(&mut asset, |_| mesh, 12);
    let before = corners(&asset);
    // Three of the twelve are mirrored and stay nodes.
    assert_eq!(asset.instance_meshes(4).unwrap(), 8);
    assert_eq!(draws(&asset), 4);
    assert!(asset.validate().is_valid(), "{:?}", asset.validate());
    assert_eq!(
        asset.document.extensions_required,
        ["EXT_mesh_gpu_instancing"]
    );
    assert_same(&before, &corners(&asset));
}

#[test]
fn materials_with_a_thickness_are_only_instanced_unscaled() {
    for (scale, saved) in [(1.0, 3), (2.0, 0)] {
        let mut asset = Asset::new("test");
        let mesh = grid(&mut asset, 3, "lens");
        let mut glass = Material::default();
        glass.extensions.insert(
            "KHR_materials_volume".into(),
            json!({"thicknessFactor": 0.1}),
        );
        let glass = asset.document.push(glass);
        asset.document[mesh].primitives[0].material = Some(glass);
        show(&mut asset, &[mesh; 4]);
        for (index, node) in asset.document.nodes.iter_mut().enumerate() {
            node.translation = Some([index as f64, 0.0, 0.0]);
            node.scale = Some([scale; 3]);
        }
        assert_eq!(asset.join_meshes(&JoinOptions::default()).unwrap(), 0);
        assert_eq!(asset.instance_meshes(2).unwrap(), saved);
    }
}
