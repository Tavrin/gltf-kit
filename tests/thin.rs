//! Dropping keyframes and vertex data nothing uses.

mod common;

use common::*;
use gltf_kit::*;
use serde_json::json;

fn animate(asset: &mut Asset, path: &str, interpolation: Option<&str>, keys: &[(f32, Vec<f32>)]) {
    let times: Vec<[f32; 1]> = keys.iter().map(|key| [key.0]).collect();
    let input = asset.add_vectors(&times, None, true).unwrap();
    let values: Vec<f32> = keys.iter().flat_map(|key| key.1.clone()).collect();
    let output = if keys[0].1.len() == 4 {
        asset.add_vectors(values.as_chunks::<4>().0, None, false)
    } else {
        asset.add_vectors(values.as_chunks::<3>().0, None, false)
    };
    if asset.document.animations.is_empty() {
        asset.document.push(Animation::default());
    }
    let animation = &mut asset.document.animations[0];
    animation.channels.push(Channel {
        sampler: animation.samplers.len() as u32,
        target: ChannelTarget {
            node: Some(Index::new(0)),
            path: path.into(),
            ..ChannelTarget::default()
        },
        ..Channel::default()
    });
    animation.samplers.push(AnimationSampler {
        input,
        interpolation: interpolation.map(Into::into),
        output: output.unwrap(),
        ..AnimationSampler::default()
    });
}

fn times(asset: &Asset, sampler: usize) -> Vec<f32> {
    let sampler = &asset.document.animations[0].samplers[sampler];
    asset.read_floats(sampler.input).unwrap()
}

#[test]
fn keys_on_the_line_between_others_go() {
    let mut asset = simple();
    // Straight up to 1 s, a turn at constant speed, a jump, and no change.
    let line = |t: f32| (t, vec![t.min(1.0) * 4.0, 1.0, 0.0]);
    let keys: Vec<_> = (0..=20).map(|i| line(i as f32 * 0.1)).collect();
    animate(&mut asset, "translation", None, &keys);
    let turn = |t: f32| (t, vec![0.0, (t * 2.5).sin(), 0.0, (t * 2.5).cos()]);
    let keys: Vec<_> = (0..=10).map(|i| turn(i as f32 * 0.1)).collect();
    animate(&mut asset, "rotation", Some("LINEAR"), &keys);
    let jump = |t: f32| (t, vec![if t < 0.45 { 1.0 } else { 2.0 }; 3]);
    let keys: Vec<_> = (0..=10).map(|i| jump(i as f32 * 0.1)).collect();
    animate(&mut asset, "scale", Some("STEP"), &keys);
    let dropped = asset.thin_animations(1e-5).unwrap();
    assert_eq!(times(&asset, 0), [0.0, 1.0, 2.0]);
    // More than half a turn needs a key on the way.
    assert_eq!(times(&asset, 1), [0.0, 0.6, 1.0]);
    assert_eq!(times(&asset, 2), [0.0, 0.5]);
    assert_eq!(dropped, 21 + 11 + 11 - 3 - 3 - 2);
    assert!(asset.validate().is_valid(), "{:?}", asset.validate());
}

#[test]
fn an_animation_without_change_keeps_its_length() {
    let mut asset = simple();
    let keys: Vec<_> = (0..5).map(|i| (i as f32, vec![1.0; 3])).collect();
    animate(&mut asset, "translation", None, &keys);
    animate(&mut asset, "scale", None, &keys);
    assert_eq!(asset.thin_animations(0.0).unwrap(), 7);
    assert_eq!(times(&asset, 0), [0.0, 4.0]);
    assert_eq!(times(&asset, 1), [0.0]);
}

#[test]
fn attributes_a_material_reads_stay() {
    let mut asset = simple();
    let normal = asset.document.meshes[0].primitives[0].attributes["NORMAL"];
    let set = asset.document.meshes[0].primitives[0].attributes["TEXCOORD_0"];
    let tangents = vec![[1.0f32, 0.0, 0.0, 1.0]; 25];
    let tangent = asset
        .add_vectors(&tangents, Some(ARRAY_BUFFER), false)
        .unwrap();
    let attributes = &mut asset.document.meshes[0].primitives[0].attributes;
    attributes.insert("TANGENT".into(), tangent);
    attributes.insert("TEXCOORD_1".into(), set);
    attributes.insert("TEXCOORD_2".into(), set);
    attributes.insert("_ID".into(), normal);
    // Without a material nothing is known.
    assert_eq!(asset.drop_unused_attributes().unwrap(), 0);
    let texture = asset.document.push(Texture::default());
    let info = TextureInfo {
        index: texture,
        ..TextureInfo::default()
    };
    let mut material = Material {
        occlusion_texture: Some(info.clone()),
        ..Material::default()
    };
    let occlusion = material.occlusion_texture.as_mut().unwrap();
    let transform = json!({ "texCoord": 1 });
    occlusion
        .extensions
        .insert("KHR_texture_transform".into(), transform);
    let material = asset.document.push(material);
    asset.document.meshes[0].primitives[0].material = Some(material);
    // The transform moves the picture to set 1; set 2 and the tangents go.
    assert_eq!(asset.drop_unused_attributes().unwrap(), 2);
    asset.document[material].occlusion_texture = None;
    asset.document[material].normal_texture = Some(info);
    assert_eq!(asset.drop_unused_attributes().unwrap(), 1);
    let left = &asset.document.meshes[0].primitives[0].attributes;
    let names: Vec<_> = left.keys().map(String::as_str).collect();
    assert_eq!(names, ["POSITION", "NORMAL", "TEXCOORD_0", "_ID"]);
}
