//! Loads arbitrary bytes and runs every operation on the result. Errors are
//! fine; panics, hangs and unbounded allocations are not.
#![no_main]

use gltf_kit::{Asset, CompressOptions, Index, JoinOptions, Limits, NoFiles};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let limits = Limits {
        max_file_bytes: 16 << 20,
        max_decoded_bytes: 16 << 20,
    };
    let _ = gltf_kit::validate_slice(data, &NoFiles, limits.clone());
    let Ok(asset) = Asset::from_slice_with(data, &NoFiles, limits.clone()) else {
        return;
    };
    for index in 0..asset.document.accessors.len() as u32 {
        let _ = asset.read_floats(Index::new(index));
        let _ = asset.read_integers(Index::new(index));
        let _ = asset.clone().update_bounds(Index::new(index));
    }
    for primitive in asset.document.meshes.iter().flat_map(|m| &m.primitives) {
        let _ = asset.read_triangles(primitive);
    }
    for index in 0..asset.document.images.len() as u32 {
        let _ = asset.image_bytes(Index::new(index));
    }
    if let Ok(glb) = asset.to_glb() {
        let _ = Asset::from_slice_with(&glb, &NoFiles, limits.clone());
    }
    let _ = asset.to_gltf("fuzz");
    let _ = asset.clone().extract_images("images");
    let mut edited = asset.clone();
    let _ = edited.decompress();
    let _ = edited.dequantize();
    let _ = edited.dedup();
    let _ = edited.prune();
    let _ = edited.thin_animations(1e-4);
    let _ = edited.drop_unused_attributes();
    let _ = edited.clone().instance_meshes(2);
    let _ = edited.join_meshes(&JoinOptions::default());
    let _ = edited.sparsify_morphs();
    let _ = edited.compress(&CompressOptions::default());
    let _ = edited.merge(asset);
    edited.join_scenes();
    let _ = edited.validate();
});
