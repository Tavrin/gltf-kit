//! Reading and writing accessor data.

use std::borrow::Cow;

use crate::asset::Asset;
use crate::error::{invalid, Error, Result};
use crate::model::*;

/// Layout of a tightly packed accessor read by [`Asset::packed`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Format {
    /// Component type.
    pub component: Component,
    /// Element shape.
    pub element: Element,
    /// Whether integers are normalized.
    pub normalized: bool,
}

impl Format {
    /// Bytes per element, matrix columns padded to four bytes.
    pub const fn size(self) -> usize {
        self.element.size(self.component)
    }
}

/// Maps one little-endian component to a float by the glTF rules.
/// `bytes` must hold at least one component.
fn component_f32(component: Component, normalized: bool, bytes: &[u8]) -> f32 {
    let value = match component {
        Component::I8 => f32::from(bytes[0] as i8),
        Component::U8 => f32::from(bytes[0]),
        Component::I16 => f32::from(i16::from_le_bytes([bytes[0], bytes[1]])),
        Component::U16 => f32::from(u16::from_le_bytes([bytes[0], bytes[1]])),
        Component::U32 => u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as f32,
        Component::F32 => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
    };
    if !normalized {
        return value;
    }
    match component {
        Component::I8 => (value / 127.0).max(-1.0),
        Component::U8 => value / 255.0,
        Component::I16 => (value / 32767.0).max(-1.0),
        Component::U16 => value / 65535.0,
        Component::U32 | Component::F32 => value,
    }
}

fn component_u32(component: Component, bytes: &[u8]) -> Option<u32> {
    match component {
        Component::U8 => Some(u32::from(bytes[0])),
        Component::U16 => Some(u32::from(u16::from_le_bytes([bytes[0], bytes[1]]))),
        Component::U32 => Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])),
        _ => None,
    }
}

/// What one operation over all accessors may still produce. Accessors can
/// overlap or have no data at all, so a small file can declare any amount.
pub(crate) struct Budget(usize);

impl Budget {
    /// The decode limit, or more for files that hold more.
    pub(crate) fn new(asset: &Asset) -> Self {
        let stored: usize = asset.buffers.iter().map(Vec::len).sum();
        Self(asset.limits.max_decoded_bytes.max(stored.saturating_mul(4)))
    }

    pub(crate) fn spend(&mut self, bytes: usize) -> Result<()> {
        self.0 = self.0.checked_sub(bytes).ok_or_else(|| {
            Error::Limit("the file declares more data than the limit allows".into())
        })?;
        Ok(())
    }
}

impl Asset {
    /// The format of an accessor.
    pub fn format(&self, index: Index<Accessor>) -> Result<Format> {
        let accessor = self.document.get(index)?;
        let (Some(component), Some(element)) = (accessor.component(), accessor.element()) else {
            return Err(invalid(format!(
                "accessor {} has an undefined type",
                index.raw()
            )));
        };
        Ok(Format {
            component,
            element,
            normalized: accessor.is_normalized(),
        })
    }

    /// The elements of an accessor, tightly packed: stride removed, sparse
    /// replacements applied, zeros when there is no buffer view.
    pub fn packed(&self, index: Index<Accessor>) -> Result<Cow<'_, [u8]>> {
        let format = self.format(index)?;
        let accessor = self.document.get(index)?;
        let size = format.size();
        let bad = |what: &str| invalid(format!("accessor {} {what}", index.raw()));
        let count = usize::try_from(accessor.count).map_err(|_| bad("is too long"))?;
        let total = count
            .checked_mul(size)
            .filter(|total| *total <= self.limits.max_decoded_bytes)
            .ok_or_else(|| {
                Error::Limit(format!(
                    "accessor {} needs more than {} bytes",
                    index.raw(),
                    self.limits.max_decoded_bytes
                ))
            })?;
        let mut data = match accessor.buffer_view {
            None => Cow::Owned(vec![0; total]),
            Some(view_index) => {
                let bytes = self.view_bytes(view_index)?;
                let stride = self.document.get(view_index)?.byte_stride;
                let stride = stride.map_or(size, |stride| stride as usize);
                let start = usize::try_from(accessor.byte_offset.unwrap_or(0))
                    .map_err(|_| bad("exceeds its buffer view"))?;
                let bytes = bytes
                    .get(start..)
                    .ok_or_else(|| bad("exceeds its buffer view"))?;
                let needed = match count.checked_sub(1) {
                    None => 0,
                    Some(last) => last
                        .checked_mul(stride)
                        .and_then(|offset| offset.checked_add(size))
                        .ok_or_else(|| bad("exceeds its buffer view"))?,
                };
                if needed > bytes.len() {
                    return Err(bad("exceeds its buffer view"));
                }
                if stride == size {
                    Cow::Borrowed(&bytes[..total])
                } else {
                    let mut packed = Vec::with_capacity(total);
                    for element in 0..count {
                        packed.extend_from_slice(&bytes[element * stride..][..size]);
                    }
                    Cow::Owned(packed)
                }
            }
        };
        if let Some(sparse) = &accessor.sparse {
            let component = Component::from_gl(sparse.indices.component_type)
                .ok_or_else(|| bad("has an undefined sparse index type"))?;
            let sparse_count =
                usize::try_from(sparse.count).map_err(|_| bad("has too many sparse elements"))?;
            let slice = |view: Index<BufferView>, offset: Option<u64>, size: usize| {
                let start = usize::try_from(offset.unwrap_or(0)).ok();
                let bytes = self.view_bytes(view)?;
                start
                    .and_then(|start| bytes.get(start..))
                    .and_then(|bytes| bytes.get(..sparse_count.checked_mul(size)?))
                    .ok_or_else(|| bad("has sparse data outside its buffer view"))
            };
            let indices = slice(
                sparse.indices.buffer_view,
                sparse.indices.byte_offset,
                component.size(),
            )?;
            let values = slice(sparse.values.buffer_view, sparse.values.byte_offset, size)?;
            let output = data.to_mut();
            for (raw, value) in indices
                .chunks_exact(component.size())
                .zip(values.chunks_exact(size))
            {
                let target = component_u32(component, raw)
                    .ok_or_else(|| bad("has a signed sparse index type"))?
                    as usize;
                if target >= count {
                    return Err(bad("has a sparse index out of range"));
                }
                output[target * size..][..size].copy_from_slice(value);
            }
        }
        Ok(data)
    }

    /// An error when `count` elements of `size` bytes exceed the decode limit.
    fn bounded(&self, count: usize, size: usize) -> Result<()> {
        let limit = self.limits.max_decoded_bytes;
        match count.checked_mul(size) {
            Some(bytes) if bytes <= limit => Ok(()),
            _ => Err(Error::Limit(format!(
                "{count} elements need more than {limit} bytes"
            ))),
        }
    }

    /// All components of an accessor as floats, normalized integers mapped
    /// to `[0, 1]` or `[-1, 1]`, matrix padding removed.
    pub fn read_floats(&self, index: Index<Accessor>) -> Result<Vec<f32>> {
        let format = self.format(index)?;
        let data = self.packed(index)?;
        let (columns, rows) = format.element.shape();
        let width = format.component.size();
        let count = data.len() / format.size().max(1);
        self.bounded(count, columns * rows * 4)?;
        if format.component == Component::F32 {
            return Ok(data
                .as_chunks::<4>()
                .0
                .iter()
                .map(|bytes| f32::from_le_bytes(*bytes))
                .collect());
        }
        let mut values = Vec::with_capacity(count * columns * rows);
        let column_size = format.size() / columns;
        for column in data.chunks_exact(column_size) {
            for bytes in column[..rows * width].chunks_exact(width) {
                values.push(component_f32(format.component, format.normalized, bytes));
            }
        }
        Ok(values)
    }

    /// An accessor as `N`-component float vectors; an error if it has another width.
    pub fn read_vectors<const N: usize>(&self, index: Index<Accessor>) -> Result<Vec<[f32; N]>> {
        let element = self.format(index)?.element;
        if element.components() != N {
            return Err(invalid(format!(
                "accessor {} is {}, expected {N} components",
                index.raw(),
                element.name()
            )));
        }
        let mut values = Vec::new();
        for chunk in self.read_floats(index)?.as_chunks::<N>().0 {
            values.push(*chunk);
        }
        Ok(values)
    }

    /// An unsigned integer accessor (indices, joints), all components in order.
    pub fn read_integers(&self, index: Index<Accessor>) -> Result<Vec<u32>> {
        let format = self.format(index)?;
        let data = self.packed(index)?;
        if format.element.shape().0 != 1 {
            return Err(invalid(format!("accessor {} is a matrix", index.raw())));
        }
        self.bounded(data.len() / format.component.size(), 4)?;
        data.chunks_exact(format.component.size())
            .map(|bytes| component_u32(format.component, bytes))
            .collect::<Option<Vec<u32>>>()
            .ok_or_else(|| {
                invalid(format!(
                    "accessor {} is {}, expected unsigned integers",
                    index.raw(),
                    format.component.name()
                ))
            })
    }

    /// The triangles of a primitive as a list of vertex indices: strips and
    /// fans are unrolled and a missing index buffer is filled in. `None` for
    /// points and lines.
    pub fn read_triangles(&self, primitive: &Primitive) -> Result<Option<Vec<u32>>> {
        let topology = primitive
            .topology()
            .ok_or_else(|| invalid("a primitive has an undefined mode"))?;
        if !matches!(
            topology,
            Topology::Triangles | Topology::TriangleStrip | Topology::TriangleFan
        ) {
            return Ok(None);
        }
        let vertices = match primitive.attributes.first() {
            Some((_, accessor)) => self.document.get(*accessor)?.count,
            None => 0,
        };
        let sequence = match primitive.indices {
            Some(indices) => self.read_integers(indices)?,
            None => {
                let count = u32::try_from(vertices)
                    .ok()
                    .filter(|count| *count as usize <= self.limits.max_decoded_bytes / 4)
                    .ok_or_else(|| Error::Limit("a primitive has too many vertices".into()))?;
                (0..count).collect()
            }
        };
        if let Some(index) = sequence.iter().find(|index| u64::from(**index) >= vertices) {
            return Err(invalid(format!(
                "a primitive uses vertex {index} of {vertices}"
            )));
        }
        // Strips and fans have up to three times as many corners unrolled.
        if topology != Topology::Triangles {
            self.bounded(sequence.len(), 12)?;
        }
        Ok(Some(match topology {
            Topology::TriangleStrip => sequence
                .windows(3)
                .enumerate()
                .flat_map(|(position, t)| {
                    if position % 2 == 0 {
                        [t[0], t[1], t[2]]
                    } else {
                        [t[0], t[2], t[1]]
                    }
                })
                .collect(),
            Topology::TriangleFan => match sequence.split_first() {
                Some((center, rest)) => rest
                    .windows(2)
                    .flat_map(|edge| [edge[0], edge[1], *center])
                    .collect(),
                None => Vec::new(),
            },
            _ => {
                let mut sequence = sequence;
                sequence.truncate(sequence.len() / 3 * 3);
                sequence
            }
        }))
    }

    /// Appends an accessor over tightly packed little-endian elements. Vertex
    /// attributes get a stride of a multiple of four, as glTF requires, and
    /// `min`/`max` are computed when `bounds` is set.
    pub fn add_accessor(
        &mut self,
        format: Format,
        packed: &[u8],
        target: Option<u32>,
        bounds: bool,
    ) -> Result<Index<Accessor>> {
        let size = format.size();
        if !packed.len().is_multiple_of(size) {
            return Err(invalid("accessor data is not a whole number of elements"));
        }
        let count = packed.len() / size;
        let stride = size.next_multiple_of(4);
        let view = if target == Some(ARRAY_BUFFER) && stride != size {
            let mut padded = Vec::with_capacity(count * stride);
            for element in packed.chunks_exact(size) {
                padded.extend_from_slice(element);
                padded.resize(padded.len() + stride - size, 0);
            }
            self.add_view(&padded, Some(stride as u64), target)
        } else {
            self.add_view(packed, None, target)
        };
        let mut accessor = Accessor {
            buffer_view: Some(view),
            component_type: format.component.gl(),
            normalized: format.normalized.then_some(true),
            count: count as u64,
            kind: format.element.name().to_owned(),
            ..Accessor::default()
        };
        if bounds {
            (accessor.min, accessor.max) = json_bounds(format, packed);
        }
        Ok(self.document.push(accessor))
    }

    /// Appends float vectors as an accessor.
    pub fn add_vectors<const N: usize>(
        &mut self,
        values: &[[f32; N]],
        target: Option<u32>,
        bounds: bool,
    ) -> Result<Index<Accessor>> {
        let element = match N {
            1 => Element::Scalar,
            2 => Element::Vec2,
            3 => Element::Vec3,
            4 => Element::Vec4,
            16 => Element::Mat4,
            _ => {
                return Err(Error::Unsupported(format!(
                    "no accessor type has {N} floats"
                )))
            }
        };
        let bytes: Vec<u8> = values
            .iter()
            .flatten()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        let format = Format {
            component: Component::F32,
            element,
            normalized: false,
        };
        self.add_accessor(format, &bytes, target, bounds)
    }

    /// Appends vertex indices, as 16-bit when they fit and 32-bit otherwise.
    pub fn add_indices(&mut self, indices: &[u32]) -> Result<Index<Accessor>> {
        let (format, bytes) = pack_indices(indices);
        self.add_accessor(format, &bytes, Some(ELEMENT_ARRAY_BUFFER), false)
    }
}

/// Vertex indices in the smallest format [`Asset::add_indices`] uses.
pub(crate) fn pack_indices(indices: &[u32]) -> (Format, Vec<u8>) {
    // 65535 is the primitive restart value and must not be used.
    let small = indices.iter().all(|index| *index < 65535);
    let (component, bytes): (_, Vec<u8>) = if small {
        let bytes = indices.iter().flat_map(|i| (*i as u16).to_le_bytes());
        (Component::U16, bytes.collect())
    } else {
        let bytes = indices.iter().flat_map(|i| i.to_le_bytes());
        (Component::U32, bytes.collect())
    };
    let format = Format {
        component,
        element: Element::Scalar,
        normalized: false,
    };
    (format, bytes)
}

/// [`component_bounds`] for a document. JSON has no infinities and NaN, so
/// data that reaches them gets no bounds.
pub(crate) fn json_bounds(format: Format, packed: &[u8]) -> (Vec<f64>, Vec<f64>) {
    let (min, max) = component_bounds(format, packed);
    if min.iter().chain(&max).all(|value| value.is_finite()) {
        (min, max)
    } else {
        (Vec::new(), Vec::new())
    }
}

/// Per-component minimum and maximum of packed elements, in stored units as
/// `accessor.min` and `accessor.max` expect. Empty for no elements.
pub(crate) fn component_bounds(format: Format, packed: &[u8]) -> (Vec<f64>, Vec<f64>) {
    let (columns, rows) = format.element.shape();
    let width = format.component.size();
    let column_size = format.size() / columns;
    let mut min = vec![f32::INFINITY; columns * rows];
    let mut max = vec![f32::NEG_INFINITY; columns * rows];
    let mut min_u32 = vec![u32::MAX; columns * rows];
    let mut max_u32 = vec![0; columns * rows];
    if packed.is_empty() {
        return (Vec::new(), Vec::new());
    }
    for element in packed.chunks_exact(format.size()) {
        for column in 0..columns {
            for row in 0..rows {
                let bytes = &element[column * column_size + row * width..];
                let slot = column * rows + row;
                if format.component == Component::U32 {
                    // Floats cannot hold every 32-bit integer.
                    let value = component_u32(format.component, bytes).unwrap_or(0);
                    min_u32[slot] = min_u32[slot].min(value);
                    max_u32[slot] = max_u32[slot].max(value);
                } else {
                    let value = component_f32(format.component, false, bytes);
                    min[slot] = min[slot].min(value);
                    max[slot] = max[slot].max(value);
                }
            }
        }
    }
    if format.component == Component::U32 {
        (
            min_u32.into_iter().map(f64::from).collect(),
            max_u32.into_iter().map(f64::from).collect(),
        )
    } else {
        (
            min.into_iter().map(f64::from).collect(),
            max.into_iter().map(f64::from).collect(),
        )
    }
}
