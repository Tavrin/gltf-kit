//! `EXT_meshopt_compression`: writing.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use meshoptimizer_rs::codec::{self, ExpMode, IndexEncoding, VertexEncoding};
use meshoptimizer_rs::Workspace;
use serde_json::json;

use crate::accessor::{Budget, Format};
use crate::asset::Asset;
use crate::error::{invalid, Error, Result};
use crate::model::*;
use crate::refs::Kind;

const NAME: &str = "EXT_meshopt_compression";

/// Fewer bits make unit vectors miss the tolerance of the validator.
const UNIT_BITS: u32 = 10;

/// How [`Asset::compress`] stores float data. Integer data is always exact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompressOptions {
    /// Mantissa bits, sign included, kept of float vertex data and animated
    /// vectors, 1 to 24. The error is relative to the largest coordinate of
    /// the accessor: at most `2^(1 - bits)` of it. Normals, tangents and
    /// four-component animated values keep at least 10 bits, so that unit
    /// vectors stay valid. Skin weights, custom attributes (`_NAME`), key
    /// times and animated scalars are always exact. `None` keeps every float
    /// exactly, at two to three times the size.
    pub float_bits: Option<u32>,
}

impl Default for CompressOptions {
    fn default() -> Self {
        Self {
            float_bits: Some(15),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Use {
    Vertex,
    TriangleIndices,
    OtherIndices,
    Animation,
}

impl Asset {
    /// Compresses vertex, index and animation data with
    /// `EXT_meshopt_compression`, which readers must then support.
    /// Compress last: accessors cannot be read until [`Asset::decompress`].
    pub fn compress(&mut self, options: &CompressOptions) -> Result<()> {
        if self.is_compressed() {
            return Err(Error::Unsupported("the asset is already compressed".into()));
        }
        if options
            .float_bits
            .is_some_and(|bits| !(1..=24).contains(&bits))
        {
            return Err(invalid("float_bits must be between 1 and 24"));
        }
        let mut uses: BTreeMap<Index<Accessor>, (Use, &str)> = BTreeMap::new();
        // Weights must add up to 1 and custom attributes may hold identifiers.
        let mut exact: BTreeSet<Index<Accessor>> = BTreeSet::new();
        self.document.visit_refs(&mut |kind, index, pointer| {
            if kind == Kind::Accessor && pointer.contains("/EXT_mesh_gpu_instancing/") {
                exact.insert(Index::new(*index));
            }
        });
        let mut directions: BTreeSet<Index<Accessor>> = BTreeSet::new();
        let mut note = |accessor: Index<Accessor>, usage: Use, semantic| {
            uses.entry(accessor)
                .and_modify(|(known, _): &mut (Use, &str)| {
                    // Shared between a triangle list and anything else.
                    if *known != usage && *known == Use::TriangleIndices {
                        *known = usage;
                    }
                })
                .or_insert((usage, semantic));
        };
        for primitive in self
            .document
            .meshes
            .iter()
            .flat_map(|mesh| &mesh.primitives)
        {
            for (semantic, accessor) in primitive
                .attributes
                .iter()
                .chain(primitive.targets.iter().flatten())
            {
                note(*accessor, Use::Vertex, semantic.as_str());
                if semantic.starts_with('_') || semantic.starts_with("WEIGHTS_") {
                    exact.insert(*accessor);
                } else if matches!(semantic.as_str(), "NORMAL" | "TANGENT") {
                    directions.insert(*accessor);
                }
            }
            if let Some(indices) = primitive.indices {
                let triangles = primitive.topology() == Some(Topology::Triangles);
                note(
                    indices,
                    if triangles {
                        Use::TriangleIndices
                    } else {
                        Use::OtherIndices
                    },
                    "",
                );
            }
        }
        for sampler in self.document.animations.iter().flat_map(|a| &a.samplers) {
            note(sampler.input, Use::Animation, "");
            note(sampler.output, Use::Animation, "");
            exact.insert(sampler.input);
            directions.insert(sampler.output);
        }
        let skins = self.document.skins.iter();
        exact.extend(skins.filter_map(|skin| skin.inverse_bind_matrices));

        // Data of one kind shares a view, which keeps the JSON small.
        let mut groups: Vec<(Use, Option<u32>, Vec<Index<Accessor>>)> = Vec::new();
        let mut places = HashMap::new();
        for (index, (usage, semantic)) in uses {
            let accessor = self.document.get(index)?;
            // Sparse accessors are already small, and empty ones have no data.
            if accessor.sparse.is_some() || accessor.buffer_view.is_none() || accessor.count == 0 {
                continue;
            }
            let format = self.format(index)?;
            let scalar = usage == Use::Animation && format.element == Element::Scalar;
            let unit = directions.contains(&index)
                && (usage == Use::Vertex || format.element == Element::Vec4);
            let bits = match options.float_bits {
                _ if scalar || exact.contains(&index) => None,
                Some(bits) if unit => Some(bits.max(UNIT_BITS)),
                bits => bits,
            };
            let place = *places
                .entry((usage, semantic, format, bits))
                .or_insert_with(|| {
                    groups.push((usage, bits, Vec::new()));
                    groups.len() - 1
                });
            groups[place].2.push(index);
        }

        let mut asset = self.clone();
        let mut workspace = Workspace::default();
        let mut budget = Budget::new(self);
        // The decoded data has no bytes in the file, only a declared size.
        let placeholder = Index::<Buffer>::new(asset.document.buffers.len() as u32);
        let mut placeholder_length = 0u64;
        let mut changes = Vec::new();
        for (usage, bits, members) in groups {
            let mut streams: Vec<Stream> = Vec::new();
            for index in members {
                let packed = self.packed(index)?;
                budget.spend(packed.len())?;
                let bad =
                    |error| invalid(format!("cannot compress accessor {}: {error}", index.raw()));
                let prepared = prepare(self.format(index)?, &packed, usage, bits, &mut workspace);
                let Some((stream, bounds)) = prepared.map_err(bad)? else {
                    continue;
                };
                let same = |other: &&mut Stream| {
                    (other.stride, other.mode, other.filter)
                        == (stream.stride, stream.mode, stream.filter)
                };
                let target = match streams.iter_mut().find(same) {
                    Some(target) => target,
                    None => {
                        streams.push(Stream {
                            data: Vec::new(),
                            indices: Vec::new(),
                            count: 0,
                            members: Vec::new(),
                            ..stream
                        });
                        let last = streams.len() - 1;
                        &mut streams[last]
                    }
                };
                let offset = target.count * target.stride;
                target.members.push((index, offset as u64, bounds));
                target.count += stream.count;
                target.data.extend(stream.data);
                target.indices.extend(stream.indices);
            }
            for stream in streams {
                let bytes = stream
                    .encode(&mut workspace)
                    .map_err(|error| invalid(format!("cannot compress the data: {error}")))?;
                let source = asset.add_view(&bytes, None, None);
                let source = asset
                    .document
                    .buffer_views
                    .pop()
                    .ok_or_else(|| Error::Missing(format!("buffer view {}", source.raw())))?;
                let length = stream.count * stream.stride;
                let mut payload = json!({
                    "buffer": source.buffer.raw(),
                    "byteOffset": source.byte_offset.unwrap_or(0),
                    "byteLength": source.byte_length,
                    "byteStride": stream.stride,
                    "count": stream.count,
                    "mode": stream.mode,
                });
                if let Some(filter) = stream.filter {
                    payload["filter"] = filter.into();
                }
                let mut view = BufferView {
                    buffer: placeholder,
                    byte_offset: (placeholder_length != 0).then_some(placeholder_length),
                    byte_length: length as u64,
                    byte_stride: (usage == Use::Vertex).then_some(stream.stride as u64),
                    target: match usage {
                        Use::Vertex => Some(ARRAY_BUFFER),
                        Use::Animation => None,
                        _ => Some(ELEMENT_ARRAY_BUFFER),
                    },
                    ..BufferView::default()
                };
                view.extensions.insert(NAME.to_owned(), payload);
                placeholder_length += (length as u64).next_multiple_of(4);
                changes.push((view, stream.members));
            }
        }
        if changes.is_empty() {
            return Ok(());
        }
        for (view, members) in changes {
            let view = asset.document.push(view);
            for (index, offset, bounds) in members {
                let accessor = &mut asset.document[index];
                accessor.buffer_view = Some(view);
                accessor.byte_offset = (offset != 0).then_some(offset);
                // Rounding moved values, so the declared bounds must follow.
                if let (Some((min, max)), false) = (bounds, accessor.min.is_empty()) {
                    (accessor.min, accessor.max) = (min, max);
                }
            }
        }
        // Views were addressed to the placeholder before it existed; a new
        // data buffer may have taken its index.
        let actual = Index::<Buffer>::new(asset.document.buffers.len() as u32);
        for view in &mut asset.document.buffer_views {
            if view.extensions.contains_key(NAME) {
                view.buffer = actual;
            }
        }
        let mut buffer = Buffer {
            byte_length: placeholder_length,
            ..Buffer::default()
        };
        buffer
            .extensions
            .insert(NAME.to_owned(), json!({"fallback": true}));
        asset.document.push(buffer);
        asset.buffers.push(Vec::new());
        asset.document.use_extension(NAME, true);
        asset.compact()?;
        *self = asset;
        Ok(())
    }
}

/// Smallest and largest value of each component.
type Bounds = (Vec<f64>, Vec<f64>);

/// The data of one buffer view before the codec.
struct Stream {
    stride: usize,
    count: usize,
    mode: &'static str,
    filter: Option<&'static str>,
    /// Elements, filtered already; empty for indices.
    data: Vec<u8>,
    indices: Vec<u32>,
    /// The accessors in it, where they start and their new bounds.
    members: Vec<(Index<Accessor>, u64, Option<Bounds>)>,
}

impl Stream {
    fn encode(&self, workspace: &mut Workspace) -> Result<Vec<u8>, meshoptimizer_rs::Error> {
        match self.mode {
            "TRIANGLES" => {
                codec::encode_index_buffer(&self.indices, IndexEncoding::DEFAULT, workspace)
            }
            "INDICES" => {
                codec::encode_index_sequence(&self.indices, IndexEncoding::DEFAULT, workspace)
            }
            // Version 0 is the one the EXT extension allows.
            _ => codec::encode_vertex_buffer(
                &self.data,
                self.count,
                self.stride,
                VertexEncoding::new(0, 0)?,
                workspace,
            ),
        }
    }
}

/// Unpacks indices, or pads and filters elements; `None` for data the
/// extension cannot hold.
fn prepare(
    format: Format,
    packed: &[u8],
    usage: Use,
    float_bits: Option<u32>,
    workspace: &mut Workspace,
) -> Result<Option<(Stream, Option<Bounds>)>, meshoptimizer_rs::Error> {
    let size = format.size();
    let count = packed.len() / size;
    if matches!(usage, Use::TriangleIndices | Use::OtherIndices) {
        let indices: Vec<u32> = match format.component {
            Component::U16 => packed
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| u32::from(u16::from_le_bytes(*b)))
                .collect(),
            Component::U32 => packed
                .as_chunks::<4>()
                .0
                .iter()
                .map(|b| u32::from_le_bytes(*b))
                .collect(),
            // The extension has no 8-bit indices.
            _ => return Ok(None),
        };
        let triangles = usage == Use::TriangleIndices && count.is_multiple_of(3);
        let stream = Stream {
            stride: size,
            count,
            mode: if triangles { "TRIANGLES" } else { "INDICES" },
            filter: None,
            data: Vec::new(),
            indices,
            members: Vec::new(),
        };
        return Ok(Some((stream, None)));
    }
    let stride = size.next_multiple_of(4);
    if stride > 256 || (usage == Use::Animation && stride != size) {
        // Animation data cannot have a stride, so it cannot be padded.
        return Ok(None);
    }
    let mut data = Vec::with_capacity(count * stride);
    for element in packed.chunks_exact(size) {
        data.extend_from_slice(element);
        data.resize(data.len() + stride - size, 0);
    }
    let mut filter = None;
    let mut bounds = None;
    let floats: Vec<f32> = match (format.component, float_bits) {
        (Component::F32, Some(_)) => {
            let words = data.as_chunks::<4>().0.iter();
            words.map(|b| f32::from_le_bytes(*b)).collect()
        }
        _ => Vec::new(),
    };
    // The filter cannot hold infinities and NaN; such data stays as it is.
    let finite = !floats.is_empty() && floats.iter().all(|value| value.is_finite());
    if let (Some(bits), true) = (float_bits, finite) {
        // One exponent per component keeps the error uniform over the accessor.
        data = codec::encode_filter_exp(
            count,
            stride,
            bits,
            &floats,
            ExpMode::SharedComponent,
            workspace,
        )?;
        filter = Some("EXPONENTIAL");
        let mut decoded = data.clone();
        codec::decode_filter_exp(&mut decoded, count, stride, workspace)?;
        bounds = Some(crate::accessor::component_bounds(format, &decoded));
    }
    let stream = Stream {
        stride,
        count,
        mode: "ATTRIBUTES",
        filter,
        data,
        indices: Vec::new(),
        members: Vec::new(),
    };
    Ok(Some((stream, bounds)))
}
