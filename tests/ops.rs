//! Pruning, merging, deduplication and compaction.

mod common;

use common::*;
use gltf_kit::*;
use serde_json::json;

#[test]
fn prune_rewrites_every_kind_of_index() {
    let mut asset = rich();
    assert!(asset.validate().is_valid(), "{:?}", asset.validate());
    let used = asset
        .read_floats(asset.document.meshes[1].primitives[0].attributes["POSITION"])
        .unwrap();
    let before: usize = asset.buffers.iter().map(Vec::len).sum();
    let removed = asset.prune().unwrap();
    assert_eq!(removed["nodes"], 1);
    assert_eq!(removed["materials"], 1);
    let doc = &asset.document;
    assert_eq!(doc.meshes.len(), 1);
    assert_eq!(doc.meshes[0].name.as_deref(), Some("used"));
    assert_eq!(doc.scenes[0].nodes[0].raw(), 0);
    let primitive = &doc.meshes[0].primitives[0];
    assert_eq!(
        doc[primitive.material.unwrap()].name.as_deref(),
        Some("paint")
    );
    assert_eq!(
        primitive.extensions["KHR_materials_variants"]["mappings"][0]["material"],
        1
    );
    assert_eq!(
        doc.materials[0].extensions["KHR_materials_clearcoat"]["clearcoatTexture"]["index"],
        0
    );
    assert_eq!(doc.images[0].name.as_deref(), Some("albedo"));
    assert_eq!(
        doc.animations[0].channels[0].target.extensions["KHR_animation_pointer"]["pointer"],
        "/nodes/0/translation"
    );
    assert_eq!(
        asset.read_floats(primitive.attributes["POSITION"]).unwrap(),
        used
    );
    assert!(asset.buffers.iter().map(Vec::len).sum::<usize>() < before);
    assert!(asset.validate().is_valid(), "{:?}", asset.validate());
    assert!(asset.prune().unwrap().is_empty());
}

#[test]
fn unknown_extensions_with_integers_stop_renumbering() {
    let mut asset = rich();
    asset.document.nodes[1]
        .extensions
        .insert("ACME_socket".into(), json!({"node": 1}));
    let before = asset.clone();
    for result in [asset.prune().map(drop), asset.dedup().map(drop)] {
        assert!(matches!(result, Err(Error::UnknownExtensions(names)) if names == ["ACME_socket"]));
    }
    assert!(simple().merge(asset.clone()).is_err());
    assert_eq!(asset, before);
    // Payloads that cannot hold an index are no obstacle.
    asset.document.nodes[1].extensions["ACME_socket"] = json!({"label": "grip", "size": 0.5});
    asset.prune().unwrap();
}

#[test]
fn joints_keep_their_parents() {
    let mut asset = simple();
    let joint = asset.document.push(Node::default());
    asset.document.push(Node {
        name: Some("armature".into()),
        translation: Some([0.0, 5.0, 0.0]),
        children: vec![joint],
        ..Node::default()
    });
    let skin = asset.document.push(Skin {
        joints: vec![joint],
        ..Skin::default()
    });
    asset.document.nodes[0].skin = Some(skin);
    asset.prune().unwrap();
    assert!(asset
        .document
        .nodes
        .iter()
        .any(|node| node.name.as_deref() == Some("armature")));
}

#[test]
fn dedup_keeps_names_and_separates_roles() {
    let mut asset = Asset::new("test");
    let a = grid(&mut asset, 2, "grid");
    let b = grid(&mut asset, 2, "grid");
    let c = grid(&mut asset, 2, "other name");
    show(&mut asset, &[a, b, c]);
    // The same bytes as an index buffer, used as data.
    let indices = asset.document[a].primitives[0].indices.unwrap();
    let bytes = asset.packed(indices).unwrap().into_owned();
    let format = asset.format(indices).unwrap();
    let twin = asset
        .add_accessor(format, &bytes, Some(ARRAY_BUFFER), false)
        .unwrap();
    let removed = asset.dedup().unwrap();
    assert_eq!(removed["accessors"], 8);
    assert_eq!(removed["meshes"], 1);
    assert_eq!(asset.document.meshes.len(), 2);
    let meshes: Vec<u32> = asset
        .document
        .nodes
        .iter()
        .map(|node| node.mesh.unwrap().raw())
        .collect();
    assert_eq!(meshes, [0, 0, 1]);
    let _ = twin;
    assert_eq!(asset.document.accessors.len(), 5 - 1 + 1);
    assert!(asset.validate().is_valid(), "{:?}", asset.validate());
}

#[test]
fn merge_moves_every_index() {
    let mut first = rich();
    first.document.asset.copyright = Some("A".into());
    let mut second = rich();
    second.document.asset.copyright = Some("B".into());
    let positions = |asset: &Asset, mesh: usize| {
        let accessor = asset.document.meshes[mesh].primitives[0].attributes["POSITION"];
        asset.read_floats(accessor).unwrap()
    };
    let expected = positions(&second, 1);
    let added = first.merge(second).unwrap();
    assert_eq!(added, [Index::new(1)]);
    let doc = &first.document;
    assert_eq!(doc.asset.copyright.as_deref(), Some("A; B"));
    assert_eq!(doc.nodes[3].extensions["KHR_lights_punctual"]["light"], 1);
    let primitive = &doc.meshes[3].primitives[0];
    assert_eq!(primitive.material.unwrap().raw(), 4);
    assert_eq!(
        primitive.extensions["KHR_materials_variants"]["mappings"][0],
        json!({"material": 5, "variants": [3]})
    );
    assert_eq!(
        doc.animations[1].channels[0].target.extensions["KHR_animation_pointer"]["pointer"],
        "/nodes/3/translation"
    );
    assert_eq!(positions(&first, 3), expected);
    first.join_scenes();
    assert_eq!(first.document.scenes[0].nodes.len(), 2);
    let back = Asset::from_slice(&first.to_glb().unwrap()).unwrap();
    assert_eq!(positions(&back, 3), expected);
    assert!(back.validate().is_valid(), "{:?}", back.validate());
}

#[test]
fn merge_renames_files_that_differ() {
    let load = |bytes: &[u8]| {
        let mut asset = Asset::new("test");
        asset.document.push(Image {
            uri: Some("skin.png".into()),
            ..Image::default()
        });
        asset.files.insert("skin.png".into(), bytes.to_vec());
        asset
    };
    let mut asset = load(&[1]);
    asset.merge(load(&[2])).unwrap();
    asset.merge(load(&[1])).unwrap();
    assert_eq!(asset.document.images[1].uri.as_deref(), Some("skin-1.png"));
    assert_eq!(asset.document.images[2].uri.as_deref(), Some("skin.png"));
    assert_eq!(&*asset.image_bytes(Index::new(1)).unwrap(), [2]);
}

#[test]
fn compact_keeps_shared_ranges_shared() {
    let mut asset = simple();
    let junk = asset.add_view(&[0xee; 1000], None, None);
    assert_eq!(junk.raw(), 4);
    let mut twin = asset.document.buffer_views[0].clone();
    twin.byte_length -= 12;
    asset.document.push(twin);
    let mut accessor = asset.document.accessors[0].clone();
    accessor.buffer_view = Some(Index::new(5));
    accessor.count -= 1;
    let accessor = asset.document.push(accessor);
    asset.document.meshes[0].primitives[0]
        .attributes
        .insert("_EXTRA".into(), accessor);
    let expected = asset.read_floats(accessor).unwrap();
    let length = asset.buffers[0].len();
    asset.compact().unwrap();
    assert_eq!(asset.document.buffer_views.len(), 5);
    assert!(asset.buffers[0].len() <= length - 1000);
    assert_eq!(asset.read_floats(accessor).unwrap(), expected);
}

#[test]
fn mostly_still_morph_targets_become_sparse() {
    let mut asset = simple();
    let mesh = grid(&mut asset, 60, "face");
    asset.document.nodes[0].mesh = Some(mesh);
    let mut deltas = vec![[0.0f32; 3]; 61 * 61];
    deltas[100] = [0.0, 0.5, 0.0];
    deltas[3000] = [0.25, 0.0, 0.0];
    let target = asset
        .add_vectors(&deltas, Some(ARRAY_BUFFER), true)
        .unwrap();
    asset.document[mesh].primitives[0].targets =
        vec![[("POSITION".to_owned(), target)].into_iter().collect()];
    asset.document[mesh].weights = vec![0.0];
    let saved = asset.sparsify_morphs().unwrap();
    assert_eq!(saved, 61 * 61 * 12 - 28);
    let used = asset.document[mesh].primitives[0].targets[0]["POSITION"];
    assert_eq!(asset.read_vectors::<3>(used).unwrap(), deltas);
    assert!(asset.validate().is_valid(), "{:?}", asset.validate());
}

#[test]
fn unknown_extensions_inside_known_ones_are_seen() {
    let mut asset = rich();
    asset.document.extensions["KHR_lights_punctual"]["lights"][0]["extensions"] =
        json!({"ACME_gobo": {"texture": 1}});
    assert!(matches!(asset.prune(), Err(Error::UnknownExtensions(_))));
}

#[test]
fn merge_moves_metadata_and_light_profiles() {
    let load = |profile: &[u8]| {
        let mut asset = rich();
        let view = asset.add_view(profile, None, None);
        let doc = &mut asset.document;
        for (name, value) in [
            ("KHR_xmp_json_ld", json!({"packets": [{"dc:title": "x"}]})),
            (
                "EXT_lights_ies",
                json!({"lights": [{"bufferView": view.raw()}]}),
            ),
        ] {
            doc.extensions.insert(name.into(), value);
            doc.use_extension(name, false);
        }
        doc.animations[0]
            .extensions
            .insert("KHR_xmp_json_ld".into(), json!({"packet": 0}));
        doc.nodes[0]
            .extensions
            .insert("EXT_lights_ies".into(), json!({"light": 0}));
        asset
    };
    let mut asset = load(b"first");
    asset.merge(load(b"second")).unwrap();
    let doc = &asset.document;
    assert_eq!(doc.animations[1].extensions["KHR_xmp_json_ld"]["packet"], 1);
    assert_eq!(doc.nodes[2].extensions["EXT_lights_ies"]["light"], 1);
    let profile = &doc.extensions["EXT_lights_ies"]["lights"][1]["bufferView"];
    let view = Index::new(profile.as_u64().unwrap() as u32);
    assert_eq!(asset.view_bytes(view).unwrap(), b"second");
}

#[test]
fn merge_never_swaps_files() {
    let load = |files: &[(&str, u8)]| {
        let mut asset = Asset::new("test");
        for (uri, byte) in files {
            asset.document.push(Image {
                uri: Some((*uri).into()),
                ..Image::default()
            });
            match byte {
                0 => drop(asset.missing_files.insert((*uri).into(), "gone".into())),
                _ => drop(asset.files.insert((*uri).into(), vec![*byte])),
            }
        }
        asset
    };
    let mut asset = load(&[("a.png", 1), ("b.png", 0)]);
    // A new name must not be one the other file uses, however it is spelled.
    let other = [("a.png", 2), ("a-1.png", 3), ("./b.png", 4), ("c.png", 0)];
    asset.merge(load(&other)).unwrap();
    let images = asset.document.images.iter();
    let files: Vec<Option<u8>> = images
        .map(|image| Some(asset.files.get(image.uri.as_ref()?)?[0]))
        .collect();
    let expected = [Some(1), None, Some(2), Some(3), Some(4), None];
    assert_eq!(files, expected);
    let directory = scratch("merged");
    asset.save(directory.join("model.gltf")).unwrap();
    let back = Asset::open(directory.join("model.gltf")).unwrap();
    assert_eq!(back.files.len(), 4);
    assert_eq!(back.missing_files.len(), 2);
}

#[test]
fn merge_accepts_malformed_root_extensions() {
    let mut asset = simple();
    asset
        .document
        .extensions
        .insert("KHR_lights_punctual".into(), json!(5));
    asset.merge(rich()).unwrap();
    assert_eq!(
        asset.document.nodes[2].extensions["KHR_lights_punctual"]["light"],
        0
    );
}

#[test]
fn dedup_keeps_what_an_animation_changes() {
    let mut asset = simple();
    let mut second = asset.document.meshes[0].primitives[0].clone();
    let first = asset.document.push(Material::default());
    asset.document.meshes[0].primitives[0].material = Some(first);
    second.material = Some(asset.document.push(Material::default()));
    asset.document.meshes[0].primitives.push(second);
    let mut target = ChannelTarget {
        path: "pointer".into(),
        ..ChannelTarget::default()
    };
    target.extensions.insert(
        "KHR_animation_pointer".into(),
        json!({"pointer": "/materials/1/emissiveFactor"}),
    );
    let sampler = AnimationSampler {
        input: asset.add_vectors(&[[0.0], [1.0]], None, true).unwrap(),
        output: asset
            .add_vectors(&[[0.0; 3], [1.0; 3]], None, false)
            .unwrap(),
        ..AnimationSampler::default()
    };
    asset.document.push(Animation {
        channels: vec![Channel {
            sampler: 0,
            target,
            ..Channel::default()
        }],
        samplers: vec![sampler],
        ..Animation::default()
    });
    asset.dedup().unwrap();
    assert_eq!(asset.document.materials.len(), 2);
}

#[test]
fn merge_refuses_indices_that_point_at_nothing() {
    let mut asset = simple();
    asset.document.nodes[0].mesh = Some(Index::new(1));
    let before = asset.clone();
    assert!(matches!(asset.merge(simple()), Err(Error::Missing(_))));
    assert_eq!(asset, before);
}
