//! Turning compressed and quantized geometry into plain accessors.

use std::collections::{BTreeSet, HashMap};

use serde_json::Value;

use crate::accessor::{json_bounds, Budget, Format};
use crate::asset::Asset;
use crate::error::{invalid, Error, Result};
use crate::model::*;
use crate::refs::{Kind, MESHOPT_EXTENSIONS};

const DRACO: &str = "KHR_draco_mesh_compression";
const QUANTIZATION: &str = "KHR_mesh_quantization";

/// A Draco stream and the accessors that describe what is in it.
#[derive(Clone, PartialEq, Eq, Hash)]
struct Stream {
    view: u32,
    /// Semantic, accessor and id within the stream.
    attributes: Vec<(String, Index<Accessor>, u32)>,
    indices: Option<Index<Accessor>>,
    /// Whether the stream has faces, not only points.
    triangles: bool,
    /// Whether the indices are a triangle list, not a strip or fan.
    list: bool,
}

impl Stream {
    fn new(primitive: &Primitive, payload: &Value) -> Result<Self> {
        let topology = primitive.topology();
        let triangles = match topology {
            Some(Topology::Triangles | Topology::TriangleStrip | Topology::TriangleFan) => true,
            Some(Topology::Points) => false,
            _ => return Err(invalid("only triangles and points can be compressed")),
        };
        let number = |value: &Value| u32::try_from(value.as_u64()?).ok();
        let ids = payload
            .get("attributes")
            .and_then(Value::as_object)
            .ok_or_else(|| invalid("missing attributes"))?;
        let mut attributes = Vec::with_capacity(ids.len());
        for (semantic, id) in ids {
            let id = number(id).ok_or_else(|| invalid(format!("{semantic} has an invalid id")))?;
            let accessor = primitive.attributes.get(semantic).ok_or_else(|| {
                invalid(format!("{semantic} is not an attribute of the primitive"))
            })?;
            attributes.push((semantic.clone(), *accessor, id));
        }
        Ok(Self {
            view: payload
                .get("bufferView")
                .and_then(number)
                .ok_or_else(|| invalid("missing bufferView"))?,
            attributes,
            indices: primitive.indices,
            triangles,
            list: topology == Some(Topology::Triangles),
        })
    }

    /// The accessors the stream fills, with the id of the attribute or `None`
    /// for the indices. Points have no indices in the stream.
    fn slots(&mut self) -> impl Iterator<Item = (&mut Index<Accessor>, Option<u32>)> {
        let indices = self.indices.as_mut().filter(|_| self.triangles);
        let attributes = self.attributes.iter_mut();
        attributes
            .map(|(_, accessor, id)| (accessor, Some(*id)))
            .chain(indices.map(|accessor| (accessor, None)))
    }

    fn accessors(&self) -> Vec<Index<Accessor>> {
        self.clone()
            .slots()
            .map(|(accessor, _)| *accessor)
            .collect()
    }
}

/// One attribute of a decoded stream in the format its accessor declares.
/// Integers are copied, not converted through floats.
#[cfg(feature = "draco")]
fn draco_values(
    attribute: &draco_core::PointAttribute,
    points: usize,
    format: Format,
) -> Result<Vec<u8>> {
    use draco_core::{DataType, PointIndex};
    let width = format.element.components();
    if usize::from(attribute.num_components()) != width
        || format.size() != width * format.component.size()
    {
        return Err(invalid(format!(
            "the stream has {} components for {}",
            attribute.num_components(),
            format.element.name()
        )));
    }
    let size = format.size();
    let mut bytes = Vec::with_capacity(points * size);
    let same = matches!(
        (attribute.data_type(), format.component),
        (DataType::Int8, Component::I8)
            | (DataType::Uint8, Component::U8)
            | (DataType::Int16, Component::I16)
            | (DataType::Uint16, Component::U16)
            | (DataType::Int32 | DataType::Uint32, Component::U32)
            | (DataType::Float32, Component::F32)
    );
    if same {
        let bad = || invalid("an attribute of the stream is incomplete");
        let stride = usize::try_from(attribute.byte_stride()).map_err(|_| bad())?;
        let start = usize::try_from(attribute.byte_offset()).map_err(|_| bad())?;
        for point in 0..points as u32 {
            let value = attribute.mapped_index(PointIndex(point)).0 as usize;
            let at = value
                .checked_mul(stride)
                .and_then(|at| at.checked_add(start));
            let value = at.and_then(|at| attribute.buffer().data().get(at..at.checked_add(size)?));
            bytes.extend_from_slice(value.ok_or_else(bad)?);
        }
        return Ok(bytes);
    }
    let mut values = attribute.read_f32s(points, width);
    if values.len() != points * width {
        return Err(Error::Limit(
            "an attribute of the stream is too large".into(),
        ));
    }
    if attribute.normalized() && format.component == Component::F32 {
        let scale = match attribute.data_type() {
            DataType::Int8 => 127.0,
            DataType::Uint8 => 255.0,
            DataType::Int16 => 32767.0,
            DataType::Uint16 => 65535.0,
            _ => 1.0,
        };
        for value in &mut values {
            *value = (*value / scale).max(-1.0);
        }
    }
    for value in values {
        match format.component {
            Component::I8 => bytes.push(value as i8 as u8),
            Component::U8 => bytes.push(value as u8),
            Component::I16 => bytes.extend_from_slice(&(value as i16).to_le_bytes()),
            Component::U16 => bytes.extend_from_slice(&(value as u16).to_le_bytes()),
            Component::U32 => bytes.extend_from_slice(&(value as u32).to_le_bytes()),
            Component::F32 => bytes.extend_from_slice(&value.to_le_bytes()),
        }
    }
    Ok(bytes)
}

fn is_meshopt(view: &BufferView) -> bool {
    let mut names = MESHOPT_EXTENSIONS.iter();
    names.any(|name| view.extensions.contains_key(*name))
}

impl Asset {
    /// Decodes `EXT_meshopt_compression`, `KHR_meshopt_compression` and
    /// `KHR_draco_mesh_compression` in place, so that every accessor can be
    /// read. Quantized accessors stay quantized. Declared bounds that rounding
    /// made wrong are corrected. On error the asset is unchanged.
    pub fn decompress(&mut self) -> Result<()> {
        if !self.is_compressed() {
            return Ok(());
        }
        let mut asset = self.decoded()?;
        let compressed = |view: Option<Index<BufferView>>| {
            let view = view.and_then(|view| self.document.buffer_views.get(view.get()));
            view.is_some_and(is_meshopt)
        };
        let mut budget = Budget::new(&asset);
        for (position, accessor) in self.document.accessors.iter().enumerate() {
            let sparse = accessor.sparse.as_ref();
            let sparse = sparse.map(|sparse| sparse.values.buffer_view);
            let declared = !accessor.min.is_empty() || !accessor.max.is_empty();
            if declared && (compressed(accessor.buffer_view) || compressed(sparse)) {
                asset.correct_bounds(Index::new(position as u32), &mut budget)?;
            }
        }
        *self = asset;
        Ok(())
    }

    /// A copy without compression, its declared bounds as they were.
    pub(crate) fn decoded(&self) -> Result<Asset> {
        let mut asset = self.clone();
        asset.decode_meshopt()?;
        asset.decode_draco()?;
        asset.compact()?;
        Ok(asset)
    }

    /// Replaces the declared bounds of an accessor that its data contradicts.
    fn correct_bounds(&mut self, index: Index<Accessor>, budget: &mut Budget) -> Result<()> {
        // An accessor that cannot be read is for `validate` to report.
        let (Ok(format), Ok(packed)) = (self.format(index), self.packed(index)) else {
            return Ok(());
        };
        budget.spend(packed.len())?;
        let (min, max) = json_bounds(format, &packed);
        // JSON may hold the shortest text that gives the same float.
        let float = format.component == Component::F32;
        let same = |a: &f64, b: &f64| a == b || float && *a as f32 == *b as f32;
        let accessor = &mut self.document[index];
        for (old, new) in [(&mut accessor.min, min), (&mut accessor.max, max)] {
            let equal = old.len() == new.len() && old.iter().zip(&new).all(|(a, b)| same(a, b));
            if !old.is_empty() && !new.is_empty() && !equal {
                *old = new;
            }
        }
        Ok(())
    }

    /// Whether [`Asset::decompress`] has anything to do.
    pub fn is_compressed(&self) -> bool {
        self.document.buffer_views.iter().any(is_meshopt)
            || self
                .document
                .meshes
                .iter()
                .flat_map(|mesh| &mesh.primitives)
                .any(|primitive| primitive.extensions.contains_key(DRACO))
    }

    #[cfg(not(feature = "meshopt"))]
    fn decode_meshopt(&mut self) -> Result<()> {
        if self.document.buffer_views.iter().any(is_meshopt) {
            return Err(Error::Unsupported(
                "the file uses meshopt compression; enable the `meshopt` feature".into(),
            ));
        }
        Ok(())
    }

    #[cfg(feature = "meshopt")]
    fn decode_meshopt(&mut self) -> Result<()> {
        let mut spent = 0usize;
        for position in 0..self.document.buffer_views.len() {
            let view = &self.document.buffer_views[position];
            let Some((name, payload)) = MESHOPT_EXTENSIONS
                .iter()
                .find_map(|name| Some((*name, view.extensions.get(*name)?)))
            else {
                continue;
            };
            let decoded = self
                .decode_meshopt_view(view, name, payload, &mut spent)
                .map_err(|error| invalid(format!("{name} on buffer view {position}: {error}")))?;
            let (stride, target) = (view.byte_stride, view.target);
            let new = self.add_view(&decoded, stride, target);
            let new = self.document.buffer_views[new.get()].clone();
            self.document.buffer_views.pop();
            let view = &mut self.document.buffer_views[position];
            view.buffer = new.buffer;
            view.byte_offset = new.byte_offset;
            view.byte_length = new.byte_length;
            for name in MESHOPT_EXTENSIONS {
                view.extensions.remove(name);
            }
        }
        // Nothing points at the placeholders any more. The last ones can go
        // without renumbering the others; `compact` removes the rest unless an
        // unknown extension forbids it.
        for name in MESHOPT_EXTENSIONS {
            self.document.forget_extension(name);
        }
        let used = self.document.buffer_views.iter();
        let used = used.map(|view| view.buffer.get() + 1).max().unwrap_or(0);
        while self.document.buffers.len() > used && self.buffers.last().is_some_and(Vec::is_empty) {
            self.document.buffers.pop();
            self.buffers.pop();
        }
        for name in MESHOPT_EXTENSIONS {
            let mut buffers = self.document.buffers.iter();
            if buffers.any(|buffer| buffer.extensions.contains_key(name)) {
                self.document.use_extension(name, false);
            }
        }
        Ok(())
    }

    #[cfg(feature = "meshopt")]
    fn decode_meshopt_view(
        &self,
        view: &BufferView,
        name: &str,
        payload: &Value,
        spent: &mut usize,
    ) -> Result<Vec<u8>> {
        use meshoptimizer_rs::{codec, Workspace};
        let field = |key: &str| {
            payload
                .get(key)
                .and_then(Value::as_u64)
                .ok_or_else(|| invalid(format!("missing or invalid {key}")))
        };
        let buffer = u32::try_from(field("buffer")?).map_err(|_| invalid("invalid buffer"))?;
        let offset = match payload.get("byteOffset") {
            None => 0,
            Some(_) => field("byteOffset")?,
        };
        let source = self
            .range(Index::new(buffer), Some(offset), field("byteLength")?)
            .ok_or_else(|| invalid("compressed range exceeds its buffer"))?;
        let size = |key: &str| {
            usize::try_from(field(key)?).map_err(|_| invalid(format!("{key} is too large")))
        };
        let (stride, count) = (size("byteStride")?, size("count")?);
        let text = |key: &str| payload.get(key).and_then(Value::as_str);
        let mode = text("mode")
            .and_then(|mode| codec::Mode::parse(mode).ok())
            .ok_or_else(|| invalid("missing or unknown mode"))?;
        let khr = name == "KHR_meshopt_compression";
        let color = khr && text("filter") == Some("COLOR");
        let filter = match text("filter") {
            _ if color => codec::Filter::None,
            None => codec::Filter::None,
            Some(filter) => codec::Filter::parse(filter).map_err(|_| invalid("unknown filter"))?,
        };
        let total = count
            .checked_mul(stride)
            .filter(|total| *total as u64 == view.byte_length)
            .ok_or_else(|| invalid("byteLength is not count * byteStride"))?;
        *spent = spent.saturating_add(total);
        if *spent > self.limits.max_decoded_bytes {
            return Err(Error::Limit("the decoded size limit is reached".into()));
        }
        if !khr && mode == codec::Mode::Attributes && source.first() != Some(&0xa0) {
            return Err(invalid(
                "this vertex codec version needs KHR_meshopt_compression",
            ));
        }
        let failed = |error: meshoptimizer_rs::Error| invalid(error.to_string());
        let mut workspace = Workspace::default();
        let layout = codec::BufferView::new(mode, filter, count, stride).map_err(failed)?;
        if !khr || mode != codec::Mode::Attributes {
            return layout.decode(source, &mut workspace).map_err(failed);
        }
        // The KHR extension adds the newer vertex codec and the colour filter.
        let mut decoded =
            codec::decode_vertex_buffer(count, stride, source, &mut workspace).map_err(failed)?;
        let apply = match filter {
            _ if color => codec::decode_filter_color,
            codec::Filter::None => return Ok(decoded),
            codec::Filter::Octahedral => codec::decode_filter_oct,
            codec::Filter::Quaternion => codec::decode_filter_quat,
            codec::Filter::Exponential => codec::decode_filter_exp,
        };
        apply(&mut decoded, count, stride, &mut workspace).map_err(failed)?;
        Ok(decoded)
    }

    fn decode_draco(&mut self) -> Result<()> {
        // Another primitive may use the same accessor, uncompressed or from
        // another stream, whose vertices are in another order.
        let mut uses = vec![0usize; self.document.accessors.len()];
        self.document.visit_refs(&mut |kind, index, _| {
            if let (Kind::Accessor, Some(count)) = (kind, uses.get_mut(*index as usize)) {
                *count += 1;
            }
        });
        let mut streams = Vec::new();
        for m in 0..self.document.meshes.len() {
            for p in 0..self.document.meshes[m].primitives.len() {
                let primitive = &mut self.document.meshes[m].primitives[p];
                let Some(payload) = primitive.extensions.remove(DRACO) else {
                    continue;
                };
                let failed = |error| invalid(format!("{DRACO} on mesh {m} primitive {p}: {error}"));
                let stream = Stream::new(primitive, &payload).map_err(failed)?;
                for accessor in stream.accessors() {
                    if let Some(count) = uses.get_mut(accessor.get()) {
                        *count = count.saturating_sub(1);
                    }
                }
                streams.push((m, p, stream));
            }
        }
        let mut spent = 0usize;
        // The accessors each stream was decoded to, and the streams accessors came from.
        let mut decoded: HashMap<Stream, Stream> = HashMap::new();
        let mut sources: HashMap<Index<Accessor>, (u32, Option<u32>)> = HashMap::new();
        for (m, p, stream) in streams {
            let failed = |error| invalid(format!("{DRACO} on mesh {m} primitive {p}: {error}"));
            let result = match decoded.get(&stream) {
                Some(result) => result.clone(),
                None => {
                    let mut target = stream.clone();
                    for (accessor, id) in target.slots() {
                        let source = (stream.view, id);
                        let known = *sources.entry(*accessor).or_insert(source);
                        let shared = uses.get(accessor.get()).is_some_and(|count| *count > 0);
                        if shared || known != source {
                            let copy = self.document.get(*accessor).map_err(failed)?.clone();
                            *accessor = self.document.push(copy);
                            sources.insert(*accessor, source);
                        }
                    }
                    self.decode_draco_stream(&mut target, &mut spent)
                        .map_err(failed)?;
                    decoded.insert(stream, target.clone());
                    target
                }
            };
            let primitive = &mut self.document.meshes[m].primitives[p];
            for (semantic, accessor, _) in result.attributes {
                primitive.attributes.insert(semantic, accessor);
            }
            primitive.indices = result.indices;
            if result.triangles && primitive.topology() != Some(Topology::Triangles) {
                primitive.mode = Some(Topology::Triangles as u32);
            }
        }
        self.document.forget_extension(DRACO);
        Ok(())
    }

    #[cfg(not(feature = "draco"))]
    fn decode_draco_stream(&mut self, _: &mut Stream, _: &mut usize) -> Result<()> {
        Err(Error::Unsupported("enable the `draco` feature".into()))
    }

    /// Decodes a stream into the accessors it names, adding one for indices
    /// if the primitive has none.
    #[cfg(feature = "draco")]
    fn decode_draco_stream(&mut self, stream: &mut Stream, spent: &mut usize) -> Result<()> {
        use draco_core::{DecodeLimits, DecoderBuffer, Mesh as DracoMesh, MeshDecoder};
        let (_, first, _) = stream
            .attributes
            .first()
            .ok_or_else(|| invalid("no attributes"))?;
        let points = self.document.get(*first)?.count;
        let defaults = DecodeLimits::default();
        let left = self.limits.max_decoded_bytes.saturating_sub(*spent) as u64;
        // What the accessors declare can lower the decoder's own limits only.
        let mut limits = defaults
            .with_max_points(defaults.max_points.min(points))
            .with_max_decoded_bytes(defaults.max_decoded_bytes.min(left));
        let declared = match stream.indices {
            Some(indices) => Some(self.document.get(indices)?.count),
            None => None,
        };
        if let Some(count) = declared {
            limits = limits.with_max_faces(defaults.max_faces.min(count));
        }
        let source = self.view_bytes(Index::new(stream.view))?;
        let mut source = DecoderBuffer::new(source).with_limits(limits);
        let mut mesh = DracoMesh::new();
        MeshDecoder::new()
            .decode(&mut source, &mut mesh)
            .map_err(|error| invalid(error.to_string()))?;
        let points = mesh.num_points();

        for (_, index, id) in &stream.attributes {
            let format = self.format(*index)?;
            let count = self.document[*index].count;
            if count != points as u64 {
                return Err(invalid(format!(
                    "accessor {} declares {count} vertices, the stream has {points}",
                    index.raw(),
                )));
            }
            let attribute = mesh
                .attribute_by_unique_id(*id)
                .ok_or_else(|| invalid(format!("the stream has no attribute {id}")))?;
            let bytes = draco_values(attribute, points, format)?;
            *spent = spent.saturating_add(bytes.len());
            self.replace_accessor(*index, format, &bytes, Some(ARRAY_BUFFER))?;
        }
        if stream.triangles {
            let corners = mesh.faces().iter().flatten();
            let indices: Vec<u32> = corners.map(|corner| corner.0).collect();
            if let (true, Some(count)) = (stream.list, declared) {
                if count != indices.len() as u64 {
                    return Err(invalid(format!(
                        "the primitive declares {count} indices, the stream has {}",
                        indices.len()
                    )));
                }
            }
            let (format, bytes) = crate::accessor::pack_indices(&indices);
            *spent = spent.saturating_add(bytes.len());
            match stream.indices {
                Some(old) => {
                    self.replace_accessor(old, format, &bytes, Some(ELEMENT_ARRAY_BUFFER))?;
                }
                None => stream.indices = Some(self.add_indices(&indices)?),
            }
        }
        Ok(())
    }

    /// Points an accessor at new data, keeping its name and extras.
    pub(crate) fn replace_accessor(
        &mut self,
        index: Index<Accessor>,
        format: Format,
        packed: &[u8],
        target: Option<u32>,
    ) -> Result<()> {
        let had_bounds = !self.document.get(index)?.min.is_empty();
        self.add_accessor(format, packed, target, had_bounds)?;
        let Some(new) = self.document.accessors.pop() else {
            return Ok(());
        };
        let old = &mut self.document[index];
        old.buffer_view = new.buffer_view;
        old.byte_offset = None;
        old.sparse = None;
        old.component_type = new.component_type;
        old.normalized = new.normalized;
        old.kind = new.kind;
        old.count = new.count;
        old.min = new.min;
        old.max = new.max;
        Ok(())
    }

    /// Converts integer positions, normals, tangents, texture coordinates,
    /// their morph targets and the instance transforms of
    /// `EXT_mesh_gpu_instancing` to 32-bit floats, for readers without
    /// `KHR_mesh_quantization`.
    /// Everything else, and the core normalized formats of colours and
    /// weights, stays as stored.
    pub fn dequantize(&mut self) -> Result<()> {
        let mut targets = BTreeSet::new();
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
                let geometric = matches!(semantic.as_str(), "POSITION" | "NORMAL" | "TANGENT")
                    || semantic.starts_with("TEXCOORD_");
                if geometric {
                    targets.insert(*accessor);
                }
            }
        }
        for node in &self.document.nodes {
            let attributes = node
                .extensions
                .get("EXT_mesh_gpu_instancing")
                .and_then(|payload| payload.get("attributes")?.as_object());
            for (semantic, accessor) in attributes.into_iter().flatten() {
                if matches!(semantic.as_str(), "TRANSLATION" | "ROTATION" | "SCALE") {
                    let accessor = accessor.as_u64().and_then(|a| u32::try_from(a).ok());
                    targets.extend(accessor.map(Index::new));
                }
            }
        }
        let mut budget = Budget::new(self);
        for index in targets {
            let format = self.format(index)?;
            if format.component == Component::F32 {
                continue;
            }
            let values = self.read_floats(index)?;
            budget.spend(values.len().saturating_mul(4))?;
            let bytes: Vec<u8> = values.into_iter().flat_map(f32::to_le_bytes).collect();
            let format = Format {
                component: Component::F32,
                normalized: false,
                ..format
            };
            self.replace_accessor(index, format, &bytes, Some(ARRAY_BUFFER))?;
        }
        self.document.forget_extension(QUANTIZATION);
        self.compact()
    }

    /// Recomputes `min` and `max` of an accessor from its data. Data with
    /// infinities gets none: JSON cannot hold them.
    pub fn update_bounds(&mut self, index: Index<Accessor>) -> Result<()> {
        let format = self.format(index)?;
        let (min, max) = json_bounds(format, &self.packed(index)?);
        let accessor = &mut self.document[index];
        (accessor.min, accessor.max) = (min, max);
        Ok(())
    }
}
