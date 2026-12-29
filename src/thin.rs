//! Dropping what changes nothing: keyframes and vertex data nothing uses.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::accessor::{Budget, Format};
use crate::asset::Asset;
use crate::error::{Error, Result};
use crate::model::*;

impl Asset {
    /// Drops keyframes that interpolating between their neighbours gives
    /// anyway, and returns how many. No value the animation takes at a dropped
    /// key changes by more than `tolerance` times the largest value of its
    /// channel. Animations keep their length.
    ///
    /// Spline samplers and those that `KHR_animation_pointer` uses stay as
    /// they are. Run [`Asset::prune`] to drop the old data.
    pub fn thin_animations(&mut self, tolerance: f32) -> Result<usize> {
        if self.is_compressed() {
            return Err(Error::Unsupported(
                "decompress the asset before thinning animations".into(),
            ));
        }
        let mut dropped = 0;
        let mut budget = Budget::new(self);
        for index in 0..self.document.animations.len() {
            let animation = &self.document.animations[index];
            let mut turns = vec![false; animation.samplers.len()];
            let mut fixed = vec![false; animation.samplers.len()];
            for channel in &animation.channels {
                let sampler = channel.sampler as usize;
                if let (Some(turn), Some(fix)) = (turns.get_mut(sampler), fixed.get_mut(sampler)) {
                    *turn |= channel.target.path == "rotation";
                    *fix |= channel.target.path == "pointer";
                }
            }
            let mut thinned = Vec::new();
            let (mut before, mut after) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
            for (position, sampler) in animation.samplers.iter().enumerate() {
                let times = self.read_floats(sampler.input)?;
                let values = self.read_floats(sampler.output)?;
                budget.spend((times.len() + values.len()).saturating_mul(4))?;
                let end = times.last().copied().unwrap_or(f32::NEG_INFINITY);
                before = before.max(end);
                let width = values.len() / times.len().max(1);
                let step = match sampler.interpolation.as_deref() {
                    None | Some("LINEAR") => false,
                    Some("STEP") => true,
                    _ => {
                        after = after.max(end);
                        continue;
                    }
                };
                let usable = !fixed[position]
                    && width > 0
                    && values.len() == width * times.len()
                    && times.windows(2).all(|pair| pair[0] < pair[1])
                    && values.iter().all(|value| value.is_finite());
                let kept = if usable {
                    let track = Track {
                        times: &times,
                        values: &values,
                        width,
                        step,
                        turns: turns[position],
                    };
                    track.needed(tolerance)
                } else {
                    (0..times.len()).collect()
                };
                let last = kept.last().and_then(|key| times.get(*key));
                after = after.max(last.copied().unwrap_or(f32::NEG_INFINITY));
                if kept.len() < times.len() {
                    thinned.push((position, kept, times));
                }
            }
            // Something has to last until the end.
            if after < before {
                let longest = |(_, _, times): &&mut (usize, Vec<usize>, Vec<f32>)| {
                    times.last().copied() == Some(before)
                };
                if let Some((_, kept, times)) = thinned.iter_mut().find(longest) {
                    kept.push(times.len() - 1);
                }
            }
            for (position, kept, times) in thinned {
                dropped += times.len() - kept.len();
                let output = self.document.animations[index].samplers[position].output;
                let format = self.format(output)?;
                let packed = self.packed(output)?;
                let size = packed.len() / times.len();
                let mut bytes = Vec::with_capacity(kept.len() * size);
                for key in &kept {
                    bytes.extend_from_slice(&packed[key * size..(key + 1) * size]);
                }
                let keys: Vec<[f32; 1]> = kept.iter().map(|key| [times[*key]]).collect();
                let input = self.add_vectors(&keys, None, true)?;
                let output = self.add_accessor(Format { ..format }, &bytes, None, false)?;
                let sampler = &mut self.document.animations[index].samplers[position];
                (sampler.input, sampler.output) = (input, output);
            }
        }
        Ok(dropped)
    }

    /// Drops tangents that no material of a primitive uses, and its last sets
    /// of texture coordinates when none uses them. Returns how many attributes
    /// went. Primitives without a material keep everything, as a program may
    /// give them one. Run [`Asset::prune`] to drop the data.
    pub fn drop_unused_attributes(&mut self) -> Result<usize> {
        if self.is_compressed() {
            return Err(Error::Unsupported(
                "decompress the asset before dropping attributes".into(),
            ));
        }
        let unknown = self.document.unknown_index_extensions();
        if !unknown.is_empty() {
            return Err(Error::UnknownExtensions(unknown));
        }
        let mut needs = Vec::with_capacity(self.document.materials.len());
        for material in &self.document.materials {
            let mut need = Need::default();
            need.read(&serde_json::to_value(material)?, "");
            // It gives tangents a direction even without a texture.
            need.tangents |= material.extensions.contains_key("KHR_materials_anisotropy");
            needs.push(need);
        }
        // Animations can point at any texture transform.
        if let Some(coordinates) = needs.iter().filter_map(|need| need.sets).max() {
            if self
                .document
                .extensions_used
                .iter()
                .any(|name| name == "KHR_animation_pointer")
            {
                for need in &mut needs {
                    need.sets = Some(coordinates);
                }
            }
        }
        let mut dropped = 0;
        for primitive in self
            .document
            .meshes
            .iter_mut()
            .flat_map(|m| &mut m.primitives)
        {
            let variants = primitive.extensions.get("KHR_materials_variants");
            let mappings = variants.and_then(|v| v.get("mappings")?.as_array());
            let materials: BTreeSet<usize> = mappings
                .into_iter()
                .flatten()
                .filter_map(|mapping| Some(mapping.get("material")?.as_u64()? as usize))
                .chain(primitive.material.map(Index::get))
                .collect();
            if primitive.material.is_none()
                || primitive
                    .extensions
                    .keys()
                    .any(|n| n == "KHR_draco_mesh_compression")
            {
                continue;
            }
            let used = || materials.iter().filter_map(|index| needs.get(*index));
            let tangents = used().any(|need| need.tangents);
            let sets = used().filter_map(|need| need.sets).max();
            let unused = |name: &str| match name.strip_prefix("TEXCOORD_") {
                Some(set) => set
                    .parse::<u32>()
                    .is_ok_and(|set| sets.is_none_or(|last| set > last)),
                None => name == "TANGENT" && !tangents,
            };
            let count = |p: &Primitive| {
                p.attributes.len() + p.targets.iter().map(Attributes::len).sum::<usize>()
            };
            let before = count(primitive);
            primitive.attributes.retain(|name, _| !unused(name));
            for target in &mut primitive.targets {
                target.retain(|name, _| !unused(name));
            }
            dropped += before - count(primitive);
        }
        Ok(dropped)
    }
}

/// The vertex data a material reads.
#[derive(Default)]
struct Need {
    /// The highest set of texture coordinates.
    sets: Option<u32>,
    tangents: bool,
}

impl Need {
    fn read(&mut self, value: &Value, name: &str) {
        match value {
            Value::Object(fields) => {
                if name.ends_with("Texture") && fields.contains_key("index") {
                    let transform = fields
                        .get("extensions")
                        .and_then(|e| e.get("KHR_texture_transform")?.get("texCoord"));
                    // Readers without the extension use the plain one.
                    for set in [fields.get("texCoord"), transform] {
                        let set = set.and_then(Value::as_u64).unwrap_or(0);
                        let set = u32::try_from(set).unwrap_or(u32::MAX);
                        self.sets = Some(self.sets.map_or(set, |known| known.max(set)));
                    }
                    self.tangents |= name.to_ascii_lowercase().contains("normal");
                }
                for (name, field) in fields {
                    self.read(field, name);
                }
            }
            Value::Array(items) => {
                for item in items {
                    self.read(item, name);
                }
            }
            _ => {}
        }
    }
}

/// The keys of one sampler.
struct Track<'a> {
    times: &'a [f32],
    values: &'a [f32],
    width: usize,
    step: bool,
    turns: bool,
}

impl Track<'_> {
    fn value(&self, key: usize) -> &[f32] {
        &self.values[key * self.width..(key + 1) * self.width]
    }

    /// The keys that are needed to stay within the tolerance.
    fn needed(&self, tolerance: f32) -> Vec<usize> {
        // Longer stretches would take quadratic time to check.
        const LONGEST: usize = 512;
        let largest = self.values.iter().fold(0.0f32, |most, v| most.max(v.abs()));
        let limit = largest * tolerance.max(0.0);
        let count = self.times.len();
        let near = |a: &[f32], b: &[f32]| a.iter().zip(b).all(|(a, b)| (a - b).abs() <= limit);
        if (1..count).all(|key| near(self.value(0), self.value(key))) {
            return (0..count.min(1)).collect();
        }
        let mut kept = vec![0];
        let mut from = 0;
        for key in 1..count {
            let to = key + 1;
            let fits = if self.step {
                near(self.value(from), self.value(key))
            } else {
                to < count
                    && to - from <= LONGEST
                    && (from + 1..to).all(|between| {
                        let whole = self.times[to] - self.times[from];
                        let share = (self.times[between] - self.times[from]) / whole;
                        near(&self.between(from, to, share), self.value(between))
                    })
            };
            if !fits {
                kept.push(key);
                from = key;
            }
        }
        kept
    }

    fn between(&self, from: usize, to: usize, share: f32) -> Vec<f32> {
        let (a, b) = (self.value(from), self.value(to));
        let mut weights = (1.0 - share, share);
        if self.turns {
            // Spherical interpolation the shorter way around, as readers do.
            let cosine: f32 = a.iter().zip(b).map(|(a, b)| a * b).sum();
            let side = if cosine < 0.0 { -1.0 } else { 1.0 };
            let angle = (cosine * side).min(1.0).acos();
            if angle > 1e-3 {
                let sine = angle.sin();
                weights = (
                    ((1.0 - share) * angle).sin() / sine,
                    (share * angle).sin() / sine,
                );
            }
            weights.1 *= side;
        }
        let mixed = a.iter().zip(b).map(|(a, b)| a * weights.0 + b * weights.1);
        mixed.collect()
    }
}
