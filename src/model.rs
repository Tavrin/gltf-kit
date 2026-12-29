//! The glTF 2.0 JSON document as plain structs.
//!
//! Every struct keeps what it does not know: unknown properties land in
//! `other`, extension payloads stay in `extensions` as JSON, and optional
//! properties are `Option`s so that "absent" and "written with the default
//! value" stay different. Reading a document and writing it back therefore
//! yields the same JSON. The exceptions, all without meaning in glTF: empty
//! arrays, empty `extensions` objects and `null` values are dropped.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;

use indexmap::IndexMap;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};

/// A typed index into one of the arrays of a [`Document`].
pub struct Index<T>(u32, PhantomData<fn() -> T>);

impl<T> Index<T> {
    /// Wraps a raw index.
    pub const fn new(value: u32) -> Self {
        Self(value, PhantomData)
    }
    /// The index as a slice position.
    pub const fn get(self) -> usize {
        self.0 as usize
    }
    /// The index as stored in the file.
    pub const fn raw(self) -> u32 {
        self.0
    }
    pub(crate) fn slot(&mut self) -> &mut u32 {
        &mut self.0
    }
}

impl<T> Clone for Index<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for Index<T> {}
impl<T> PartialEq for Index<T> {
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}
impl<T> Eq for Index<T> {}
impl<T> PartialOrd for Index<T> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl<T> Ord for Index<T> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.cmp(&other.0)
    }
}
impl<T> Hash for Index<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.hash(state);
    }
}
impl<T> fmt::Debug for Index<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#{}", self.0)
    }
}
impl<T> Serialize for Index<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u32(self.0)
    }
}
impl<'de, T> Deserialize<'de> for Index<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        integer(deserializer).map(Self::new)
    }
}

/// Reads a non-negative integer. Some exporters write `24.0`; that is accepted,
/// `24.5` is not.
struct Integer(u64);

impl<'de> Deserialize<'de> for Integer {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;
        impl serde::de::Visitor<'_> for Visitor {
            type Value = Integer;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a non-negative integer")
            }
            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Integer, E> {
                Ok(Integer(value))
            }
            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Integer, E> {
                u64::try_from(value)
                    .map(Integer)
                    .map_err(|_| E::invalid_value(serde::de::Unexpected::Signed(value), &self))
            }
            fn visit_f64<E: serde::de::Error>(self, value: f64) -> Result<Integer, E> {
                if (0.0..=9_007_199_254_740_992.0).contains(&value) && value.fract() == 0.0 {
                    Ok(Integer(value as u64))
                } else {
                    Err(E::invalid_value(serde::de::Unexpected::Float(value), &self))
                }
            }
        }
        deserializer.deserialize_any(Visitor)
    }
}

fn integer<'de, D: Deserializer<'de>, N: TryFrom<u64>>(deserializer: D) -> Result<N, D::Error> {
    let Integer(value) = Integer::deserialize(deserializer)?;
    N::try_from(value).map_err(|_| serde::de::Error::custom("integer out of range"))
}

fn some_integer<'de, D: Deserializer<'de>, N: TryFrom<u64>>(
    deserializer: D,
) -> Result<Option<N>, D::Error> {
    let Some(Integer(value)) = Option::<Integer>::deserialize(deserializer)? else {
        return Ok(None);
    };
    N::try_from(value)
        .map(Some)
        .map_err(|_| serde::de::Error::custom("integer out of range"))
}

/// JSON object: extension payloads by extension name, or unknown properties.
pub type Object = Map<String, Value>;

/// Declares a glTF object: the listed fields plus `extensions`, `extras` and
/// the unknown properties, with everything absent by default.
macro_rules! object {
    ($(#[$meta:meta])* $name:ident { $($(#[$field_meta:meta])* $field:ident : $type:ty,)* }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct $name {
            $($(#[$field_meta])* pub $field: $type,)*
            /// Extension payloads by extension name.
            #[serde(default, skip_serializing_if = "Map::is_empty")]
            pub extensions: Object,
            /// Application-specific data.
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub extras: Option<Value>,
            /// Properties the glTF 2.0 schema does not define, kept as read.
            #[serde(flatten)]
            pub other: Object,
        }
    };
}

object! {
    /// The root object of a glTF file.
    Document {
        /// Version and authorship.
        asset: AssetInfo,
        /// Names of the extensions used anywhere in the file.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        extensions_used: Vec<String>,
        /// Names of the extensions a reader must support to load the file.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        extensions_required: Vec<String>,
        /// The scene to show first.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scene: Option<Index<Scene>>,
        /// Scenes.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        scenes: Vec<Scene>,
        /// Nodes.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        nodes: Vec<Node>,
        /// Meshes.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        meshes: Vec<Mesh>,
        /// Materials.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        materials: Vec<Material>,
        /// Textures.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        textures: Vec<Texture>,
        /// Images.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
        /// Texture samplers.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        samplers: Vec<Sampler>,
        /// Skins.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        skins: Vec<Skin>,
        /// Animations.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        animations: Vec<Animation>,
        /// Cameras.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        cameras: Vec<Camera>,
        /// Accessors.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        accessors: Vec<Accessor>,
        /// Buffer views.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        buffer_views: Vec<BufferView>,
        /// Buffers.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        buffers: Vec<Buffer>,
    }
}

object! {
    /// The `asset` property: version and authorship.
    AssetInfo {
        /// Copyright notice.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        copyright: Option<String>,
        /// Tool that wrote the file.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        generator: Option<String>,
        /// glTF version, `"2.0"`.
        #[serde(default)]
        version: String,
        /// Minimum glTF version a reader needs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        min_version: Option<String>,
    }
}

object! {
    /// The root nodes of a scene.
    Scene {
        /// Name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Root nodes.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        nodes: Vec<Index<Node>>,
    }
}

object! {
    /// A node of the hierarchy.
    Node {
        /// Name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Children.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        children: Vec<Index<Node>>,
        /// Camera.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        camera: Option<Index<Camera>>,
        /// Mesh.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mesh: Option<Index<Mesh>>,
        /// Skin.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skin: Option<Index<Skin>>,
        /// Column-major transform, instead of translation, rotation and scale.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        matrix: Option<[f64; 16]>,
        /// Translation.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        translation: Option<[f64; 3]>,
        /// Rotation quaternion `[x, y, z, w]`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rotation: Option<[f64; 4]>,
        /// Scale.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scale: Option<[f64; 3]>,
        /// Morph target weights.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        weights: Vec<f64>,
    }
}

object! {
    /// A mesh: one primitive per material.
    Mesh {
        /// Name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Primitives.
        #[serde(default)]
        primitives: Vec<Primitive>,
        /// Default morph target weights.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        weights: Vec<f64>,
    }
}

/// Accessors by attribute semantic (`POSITION`, `TEXCOORD_0`, `_CUSTOM`), in file order.
pub type Attributes = IndexMap<String, Index<Accessor>>;

object! {
    /// Geometry drawn with one material.
    Primitive {
        /// Vertex attributes.
        #[serde(default)]
        attributes: Attributes,
        /// Vertex indices; absent when vertices are drawn in order.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        indices: Option<Index<Accessor>>,
        /// Material.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        material: Option<Index<Material>>,
        /// Topology; see [`Primitive::topology`].
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "some_integer")]
        mode: Option<u32>,
        /// Morph targets.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        targets: Vec<Attributes>,
    }
}

object! {
    /// A PBR metallic-roughness material.
    Material {
        /// Name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Base colour, metalness and roughness.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pbr_metallic_roughness: Option<PbrMetallicRoughness>,
        /// Tangent-space normal map.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        normal_texture: Option<TextureInfo>,
        /// Occlusion map (red channel).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        occlusion_texture: Option<TextureInfo>,
        /// Emissive map.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        emissive_texture: Option<TextureInfo>,
        /// Emissive factor.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        emissive_factor: Option<[f64; 3]>,
        /// `OPAQUE`, `MASK` or `BLEND`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alpha_mode: Option<String>,
        /// Alpha threshold of `MASK`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        alpha_cutoff: Option<f64>,
        /// Whether back faces are drawn.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        double_sided: Option<bool>,
    }
}

object! {
    /// Base colour, metalness and roughness.
    PbrMetallicRoughness {
        /// Linear RGBA factor.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_color_factor: Option<[f64; 4]>,
        /// sRGB colour map with alpha.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        base_color_texture: Option<TextureInfo>,
        /// Metalness.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metallic_factor: Option<f64>,
        /// Roughness.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        roughness_factor: Option<f64>,
        /// Roughness in green, metalness in blue.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        metallic_roughness_texture: Option<TextureInfo>,
    }
}

object! {
    /// A use of a texture by a material.
    TextureInfo {
        /// Texture.
        index: Index<Texture>,
        /// `TEXCOORD_n` set.
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "some_integer")]
        tex_coord: Option<u32>,
        /// Normal scale (normal textures only).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        scale: Option<f64>,
        /// Occlusion strength (occlusion textures only).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        strength: Option<f64>,
    }
}

impl<T> Default for Index<T> {
    fn default() -> Self {
        Self::new(0)
    }
}

object! {
    /// An image with a sampler.
    Texture {
        /// Name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Sampler.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sampler: Option<Index<Sampler>>,
        /// Image; see [`Texture::images`] for images named by extensions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<Index<Image>>,
    }
}

object! {
    /// An encoded image, in a buffer view or behind a URI.
    Image {
        /// Name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Relative path or data URI.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
        /// Media type, required with `buffer_view`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mime_type: Option<String>,
        /// Buffer view holding the encoded bytes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        buffer_view: Option<Index<BufferView>>,
    }
}

object! {
    /// Texture filtering and wrapping, as WebGL enums.
    Sampler {
        /// Name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Magnification filter.
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "some_integer")]
        mag_filter: Option<u32>,
        /// Minification filter.
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "some_integer")]
        min_filter: Option<u32>,
        /// Wrapping in U.
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "some_integer")]
        wrap_s: Option<u32>,
        /// Wrapping in V.
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "some_integer")]
        wrap_t: Option<u32>,
    }
}

object! {
    /// Joints and inverse bind matrices.
    Skin {
        /// Name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Inverse bind matrices, one `MAT4` per joint.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inverse_bind_matrices: Option<Index<Accessor>>,
        /// Common root of the joints.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        skeleton: Option<Index<Node>>,
        /// Joints.
        #[serde(default)]
        joints: Vec<Index<Node>>,
    }
}

object! {
    /// Keyframe animation.
    Animation {
        /// Name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Which sampler drives which property.
        #[serde(default)]
        channels: Vec<Channel>,
        /// Keyframes.
        #[serde(default)]
        samplers: Vec<AnimationSampler>,
    }
}

object! {
    /// Connects a sampler to a target property.
    Channel {
        /// Sampler of the same animation.
        #[serde(deserialize_with = "integer")]
        sampler: u32,
        /// Animated property.
        target: ChannelTarget,
    }
}

object! {
    /// The property an animation channel drives.
    ChannelTarget {
        /// Animated node.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        node: Option<Index<Node>>,
        /// `translation`, `rotation`, `scale`, `weights`, or `pointer` with `KHR_animation_pointer`.
        #[serde(default)]
        path: String,
    }
}

object! {
    /// Keyframe times and values.
    AnimationSampler {
        /// Times in seconds.
        input: Index<Accessor>,
        /// `LINEAR`, `STEP` or `CUBICSPLINE`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interpolation: Option<String>,
        /// Values.
        output: Index<Accessor>,
    }
}

object! {
    /// A camera; exactly one of the projections is set.
    Camera {
        /// Name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// `perspective` or `orthographic`.
        #[serde(rename = "type", default)]
        kind: String,
        /// Perspective projection.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        perspective: Option<Perspective>,
        /// Orthographic projection.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        orthographic: Option<Orthographic>,
    }
}

object! {
    /// Perspective projection.
    Perspective {
        /// Width over height.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        aspect_ratio: Option<f64>,
        /// Vertical field of view in radians.
        yfov: f64,
        /// Far plane; infinite when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        zfar: Option<f64>,
        /// Near plane.
        znear: f64,
    }
}

object! {
    /// Orthographic projection.
    Orthographic {
        /// Half width.
        xmag: f64,
        /// Half height.
        ymag: f64,
        /// Far plane.
        zfar: f64,
        /// Near plane.
        znear: f64,
    }
}

object! {
    /// A typed view of buffer data.
    Accessor {
        /// Name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Buffer view; zeros when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        buffer_view: Option<Index<BufferView>>,
        /// Offset in the buffer view.
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "some_integer")]
        byte_offset: Option<u64>,
        /// Component type, as a WebGL enum; see [`Accessor::component`].
        #[serde(deserialize_with = "integer")]
        component_type: u32,
        /// Whether integers map to `[0, 1]` or `[-1, 1]`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        normalized: Option<bool>,
        /// Number of elements.
        #[serde(deserialize_with = "integer")]
        count: u64,
        /// `SCALAR`, `VEC3`, `MAT4`, ...; see [`Accessor::element`].
        #[serde(rename = "type")]
        kind: String,
        /// Largest value of each component.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        max: Vec<f64>,
        /// Smallest value of each component.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        min: Vec<f64>,
        /// Replacements for some elements.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sparse: Option<Sparse>,
    }
}

object! {
    /// Replacements for some elements of an accessor.
    Sparse {
        /// Number of replaced elements.
        #[serde(deserialize_with = "integer")]
        count: u64,
        /// Which elements.
        indices: SparseIndices,
        /// Their values.
        values: SparseValues,
    }
}

object! {
    /// Indices of replaced elements.
    SparseIndices {
        /// Buffer view.
        buffer_view: Index<BufferView>,
        /// Offset in the buffer view.
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "some_integer")]
        byte_offset: Option<u64>,
        /// Unsigned component type, as a WebGL enum.
        #[serde(deserialize_with = "integer")]
        component_type: u32,
    }
}

object! {
    /// Values of replaced elements.
    SparseValues {
        /// Buffer view.
        buffer_view: Index<BufferView>,
        /// Offset in the buffer view.
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "some_integer")]
        byte_offset: Option<u64>,
    }
}

object! {
    /// A range of a buffer.
    BufferView {
        /// Name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Buffer.
        buffer: Index<Buffer>,
        /// Offset in the buffer.
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "some_integer")]
        byte_offset: Option<u64>,
        /// Length.
        #[serde(deserialize_with = "integer")]
        byte_length: u64,
        /// Distance between vertices; tightly packed when absent.
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "some_integer")]
        byte_stride: Option<u64>,
        /// `ARRAY_BUFFER` (34962) or `ELEMENT_ARRAY_BUFFER` (34963).
        #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "some_integer")]
        target: Option<u32>,
    }
}

object! {
    /// Binary data, in the GLB container or behind a URI.
    Buffer {
        /// Name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        /// Relative path or data URI; absent for the GLB binary chunk.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        uri: Option<String>,
        /// Length.
        #[serde(deserialize_with = "integer")]
        byte_length: u64,
    }
}

/// `bufferView.target` of vertex attributes.
pub const ARRAY_BUFFER: u32 = 34962;
/// `bufferView.target` of vertex indices.
pub const ELEMENT_ARRAY_BUFFER: u32 = 34963;

/// The number format of accessor components.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Component {
    /// `BYTE`
    I8 = 5120,
    /// `UNSIGNED_BYTE`
    U8 = 5121,
    /// `SHORT`
    I16 = 5122,
    /// `UNSIGNED_SHORT`
    U16 = 5123,
    /// `UNSIGNED_INT`
    U32 = 5125,
    /// `FLOAT`
    F32 = 5126,
}

impl Component {
    /// From the WebGL enum stored in the file.
    pub const fn from_gl(value: u32) -> Option<Self> {
        Some(match value {
            5120 => Self::I8,
            5121 => Self::U8,
            5122 => Self::I16,
            5123 => Self::U16,
            5125 => Self::U32,
            5126 => Self::F32,
            _ => return None,
        })
    }
    /// The WebGL enum stored in the file.
    pub const fn gl(self) -> u32 {
        self as u32
    }
    /// Bytes per component.
    pub const fn size(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::U32 | Self::F32 => 4,
        }
    }
    /// The name the specification uses.
    pub const fn name(self) -> &'static str {
        match self {
            Self::I8 => "BYTE",
            Self::U8 => "UNSIGNED_BYTE",
            Self::I16 => "SHORT",
            Self::U16 => "UNSIGNED_SHORT",
            Self::U32 => "UNSIGNED_INT",
            Self::F32 => "FLOAT",
        }
    }
}

/// The shape of accessor elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Element {
    /// One component.
    Scalar,
    /// Two components.
    Vec2,
    /// Three components.
    Vec3,
    /// Four components.
    Vec4,
    /// 2×2 matrix.
    Mat2,
    /// 3×3 matrix.
    Mat3,
    /// 4×4 matrix.
    Mat4,
}

impl Element {
    /// From the string stored in the file.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "SCALAR" => Self::Scalar,
            "VEC2" => Self::Vec2,
            "VEC3" => Self::Vec3,
            "VEC4" => Self::Vec4,
            "MAT2" => Self::Mat2,
            "MAT3" => Self::Mat3,
            "MAT4" => Self::Mat4,
            _ => return None,
        })
    }
    /// The string stored in the file.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Scalar => "SCALAR",
            Self::Vec2 => "VEC2",
            Self::Vec3 => "VEC3",
            Self::Vec4 => "VEC4",
            Self::Mat2 => "MAT2",
            Self::Mat3 => "MAT3",
            Self::Mat4 => "MAT4",
        }
    }
    /// Components per element.
    pub const fn components(self) -> usize {
        match self {
            Self::Scalar => 1,
            Self::Vec2 => 2,
            Self::Vec3 => 3,
            Self::Vec4 | Self::Mat2 => 4,
            Self::Mat3 => 9,
            Self::Mat4 => 16,
        }
    }
    /// Columns and rows; vectors have one column.
    pub(crate) const fn shape(self) -> (usize, usize) {
        match self {
            Self::Mat2 => (2, 2),
            Self::Mat3 => (3, 3),
            Self::Mat4 => (4, 4),
            _ => (1, self.components()),
        }
    }
    /// Bytes per element, with matrix columns padded to four bytes.
    pub const fn size(self, component: Component) -> usize {
        match self {
            Self::Mat2 | Self::Mat3 | Self::Mat4 => {
                let (columns, rows) = self.shape();
                columns * (rows * component.size()).next_multiple_of(4)
            }
            _ => self.components() * component.size(),
        }
    }
}

impl Accessor {
    /// The component format, or `None` for a value glTF does not define.
    pub const fn component(&self) -> Option<Component> {
        Component::from_gl(self.component_type)
    }
    /// The element shape, or `None` for a value glTF does not define.
    pub fn element(&self) -> Option<Element> {
        Element::from_name(&self.kind)
    }
    /// Whether integers are normalized.
    pub fn is_normalized(&self) -> bool {
        self.normalized == Some(true)
    }
}

/// How the vertices of a primitive form points, lines or triangles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u32)]
pub enum Topology {
    /// Points.
    Points = 0,
    /// Separate lines.
    Lines = 1,
    /// Closed line strip.
    LineLoop = 2,
    /// Line strip.
    LineStrip = 3,
    /// Separate triangles.
    Triangles = 4,
    /// Triangle strip.
    TriangleStrip = 5,
    /// Triangle fan.
    TriangleFan = 6,
}

impl Primitive {
    /// The topology (triangles when absent), or `None` for an undefined value.
    pub const fn topology(&self) -> Option<Topology> {
        Some(match self.mode {
            Some(0) => Topology::Points,
            Some(1) => Topology::Lines,
            Some(2) => Topology::LineLoop,
            Some(3) => Topology::LineStrip,
            None | Some(4) => Topology::Triangles,
            Some(5) => Topology::TriangleStrip,
            Some(6) => Topology::TriangleFan,
            Some(_) => return None,
        })
    }
}

/// Texture extensions whose payload is `{"source": image}`.
pub(crate) const TEXTURE_SOURCES: [&str; 4] = [
    "KHR_texture_basisu",
    "EXT_texture_webp",
    "EXT_texture_avif",
    "MSFT_texture_dds",
];

impl Texture {
    /// Every image of this texture: `source` first, then those named by the
    /// Basis, WebP, AVIF and DDS extensions.
    pub fn images(&self) -> impl Iterator<Item = Index<Image>> + '_ {
        self.source.into_iter().chain(
            TEXTURE_SOURCES
                .iter()
                .filter_map(|name| self.extensions.get(*name))
                .filter_map(|payload| payload.get("source")?.as_u64())
                .filter_map(|index| u32::try_from(index).ok().map(Index::new)),
        )
    }
}

impl Node {
    /// The local transform as a column-major matrix.
    pub fn local_matrix(&self) -> [f64; 16] {
        if let Some(matrix) = self.matrix {
            return matrix;
        }
        let [tx, ty, tz] = self.translation.unwrap_or([0.0; 3]);
        let [x, y, z, w] = self.rotation.unwrap_or([0.0, 0.0, 0.0, 1.0]);
        let [sx, sy, sz] = self.scale.unwrap_or([1.0; 3]);
        [
            (1.0 - 2.0 * (y * y + z * z)) * sx,
            2.0 * (x * y + z * w) * sx,
            2.0 * (x * z - y * w) * sx,
            0.0,
            2.0 * (x * y - z * w) * sy,
            (1.0 - 2.0 * (x * x + z * z)) * sy,
            2.0 * (y * z + x * w) * sy,
            0.0,
            2.0 * (x * z + y * w) * sz,
            2.0 * (y * z - x * w) * sz,
            (1.0 - 2.0 * (x * x + y * y)) * sz,
            0.0,
            tx,
            ty,
            tz,
            1.0,
        ]
    }
}

macro_rules! lookup {
    ($($type:ty => $field:ident, $label:literal;)*) => {
        $(
            impl std::ops::Index<Index<$type>> for Document {
                type Output = $type;
                /// # Panics
                /// When the index is out of range; use [`Document::get`] for untrusted files.
                fn index(&self, index: Index<$type>) -> &$type {
                    &self.$field[index.get()]
                }
            }
            impl std::ops::IndexMut<Index<$type>> for Document {
                fn index_mut(&mut self, index: Index<$type>) -> &mut $type {
                    &mut self.$field[index.get()]
                }
            }
            impl Item for $type {
                const LABEL: &'static str = $label;
                fn items(document: &Document) -> &Vec<Self> { &document.$field }
                fn items_mut(document: &mut Document) -> &mut Vec<Self> { &mut document.$field }
            }
        )*
    };
}

/// An object type stored in one of the arrays of a [`Document`].
pub trait Item: Sized {
    /// Singular name used in error messages.
    const LABEL: &'static str;
    /// The array.
    fn items(document: &Document) -> &Vec<Self>;
    /// The array.
    fn items_mut(document: &mut Document) -> &mut Vec<Self>;
}

lookup! {
    Scene => scenes, "scene";
    Node => nodes, "node";
    Mesh => meshes, "mesh";
    Material => materials, "material";
    Texture => textures, "texture";
    Image => images, "image";
    Sampler => samplers, "sampler";
    Skin => skins, "skin";
    Animation => animations, "animation";
    Camera => cameras, "camera";
    Accessor => accessors, "accessor";
    BufferView => buffer_views, "buffer view";
    Buffer => buffers, "buffer";
}

impl Document {
    /// The object behind an index, or an error naming it.
    pub fn get<T: Item>(&self, index: Index<T>) -> crate::Result<&T> {
        T::items(self)
            .get(index.get())
            .ok_or_else(|| crate::Error::Missing(format!("{} {}", T::LABEL, index.raw())))
    }

    /// Appends an object and returns its index.
    pub fn push<T: Item>(&mut self, item: T) -> Index<T> {
        let items = T::items_mut(self);
        let index = u32::try_from(items.len()).unwrap_or(u32::MAX);
        items.push(item);
        Index::new(index)
    }

    /// Adds `name` to `extensionsUsed`, and to `extensionsRequired` if asked.
    pub fn use_extension(&mut self, name: &str, required: bool) {
        for (list, wanted) in [
            (&mut self.extensions_used, true),
            (&mut self.extensions_required, required),
        ] {
            if wanted && !list.iter().any(|known| known == name) {
                list.push(name.to_owned());
            }
        }
    }

    /// Removes `name` from `extensionsUsed` and `extensionsRequired`.
    pub fn forget_extension(&mut self, name: &str) {
        self.extensions_used.retain(|known| known != name);
        self.extensions_required.retain(|known| known != name);
    }
}
