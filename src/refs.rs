//! Every index a glTF file contains, in one place.
//!
//! Removing, reordering or merging objects means rewriting every index that
//! points at them, including the ones inside extensions. [`Document::visit_refs`]
//! is the single list of where those are; pruning, merging and validation all
//! use it, so an extension only has to be taught to the crate once.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde_json::Value;

use crate::model::*;

/// What an index points at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Kind {
    /// `scenes`
    Scene,
    /// `nodes`
    Node,
    /// `meshes`
    Mesh,
    /// `materials`
    Material,
    /// `textures`
    Texture,
    /// `images`
    Image,
    /// `samplers`
    Sampler,
    /// `skins`
    Skin,
    /// `animations`
    Animation,
    /// `cameras`
    Camera,
    /// `accessors`
    Accessor,
    /// `bufferViews`
    BufferView,
    /// `buffers`
    Buffer,
    /// Lights of `KHR_lights_punctual`.
    Light,
    /// Variants of `KHR_materials_variants`.
    Variant,
    /// Lights of `EXT_lights_image_based`.
    ImageBasedLight,
    /// Light profiles of `EXT_lights_ies`.
    LightProfile,
    /// Packets of `KHR_xmp_json_ld`.
    XmpPacket,
}

impl Kind {
    /// The core kinds, each an array of [`Document`].
    pub const CORE: [Self; 13] = [
        Self::Scene,
        Self::Node,
        Self::Mesh,
        Self::Material,
        Self::Texture,
        Self::Image,
        Self::Sampler,
        Self::Skin,
        Self::Animation,
        Self::Camera,
        Self::Accessor,
        Self::BufferView,
        Self::Buffer,
    ];

    /// The kinds stored inside a root extension: extension and array name.
    pub(crate) const NESTED: [(Self, &'static str, &'static str); 5] = [
        (Self::Light, "KHR_lights_punctual", "lights"),
        (Self::Variant, "KHR_materials_variants", "variants"),
        (Self::ImageBasedLight, "EXT_lights_image_based", "lights"),
        (Self::LightProfile, "EXT_lights_ies", "lights"),
        (Self::XmpPacket, "KHR_xmp_json_ld", "packets"),
    ];

    /// The JSON array holding objects of this kind.
    pub const fn array(self) -> &'static str {
        match self {
            Self::Scene => "scenes",
            Self::Node => "nodes",
            Self::Mesh => "meshes",
            Self::Material => "materials",
            Self::Texture => "textures",
            Self::Image => "images",
            Self::Sampler => "samplers",
            Self::Skin => "skins",
            Self::Animation => "animations",
            Self::Camera => "cameras",
            Self::Accessor => "accessors",
            Self::BufferView => "bufferViews",
            Self::Buffer => "buffers",
            Self::Light | Self::ImageBasedLight | Self::LightProfile => "lights",
            Self::Variant => "variants",
            Self::XmpPacket => "packets",
        }
    }
}

/// Extensions whose indices [`Document::visit_refs`] reports, or that have none.
pub(crate) const KNOWN_EXTENSIONS: &[&str] = &[
    "CESIUM_primitive_outline",
    "EXT_lights_ies",
    "EXT_lights_image_based",
    "EXT_mesh_gpu_instancing",
    "EXT_meshopt_compression",
    "EXT_texture_avif",
    "EXT_texture_webp",
    "KHR_animation_pointer",
    "KHR_draco_mesh_compression",
    "KHR_lights_punctual",
    "KHR_materials_anisotropy",
    "KHR_materials_clearcoat",
    "KHR_materials_diffuse_transmission",
    "KHR_materials_dispersion",
    "KHR_materials_emissive_strength",
    "KHR_materials_ior",
    "KHR_materials_iridescence",
    "KHR_materials_pbrSpecularGlossiness",
    "KHR_materials_retroreflection",
    "KHR_materials_sheen",
    "KHR_materials_specular",
    "KHR_materials_transmission",
    "KHR_materials_unlit",
    "KHR_materials_variants",
    "KHR_materials_volume",
    "KHR_materials_volume_scatter",
    "KHR_mesh_quantization",
    "KHR_meshopt_compression",
    "KHR_node_hoverability",
    "KHR_node_selectability",
    "KHR_node_visibility",
    "KHR_texture_basisu",
    "KHR_texture_transform",
    "KHR_xmp_json_ld",
    "MSFT_lod",
    "MSFT_packing_normalRoughnessMetallic",
    "MSFT_packing_occlusionRoughnessMetallic",
    "MSFT_screencoverage",
    "MSFT_texture_dds",
];

type Visit<'v> = dyn FnMut(Kind, &mut u32, &str) + 'v;

struct Walker<'v> {
    path: String,
    visit: &'v mut Visit<'v>,
}

impl Walker<'_> {
    fn under(&mut self, segment: impl std::fmt::Display, run: impl FnOnce(&mut Self)) {
        let length = self.path.len();
        self.path.push('/');
        let start = self.path.len();
        let _ = write!(self.path, "{segment}");
        if self.path[start..].contains(['/', '~']) {
            let escaped = self.path[start..].replace('~', "~0").replace('/', "~1");
            self.path.replace_range(start.., &escaped);
        }
        run(self);
        self.path.truncate(length);
    }

    fn raw(&mut self, kind: Kind, name: &str, slot: &mut u32) {
        self.under(name, |w| (w.visit)(kind, slot, &w.path));
    }

    fn one<T>(&mut self, kind: Kind, name: &str, index: &mut Index<T>) {
        self.raw(kind, name, index.slot());
    }

    fn optional<T>(&mut self, kind: Kind, name: &str, index: &mut Option<Index<T>>) {
        if let Some(index) = index {
            self.one(kind, name, index);
        }
    }

    fn list<T>(&mut self, kind: Kind, name: &str, list: &mut [Index<T>]) {
        self.under(name, |w| {
            for (position, index) in list.iter_mut().enumerate() {
                w.under(position, |w| (w.visit)(kind, index.slot(), &w.path));
            }
        });
    }

    fn attributes(&mut self, name: &str, attributes: &mut Attributes) {
        self.under(name, |w| {
            for (semantic, accessor) in attributes.iter_mut() {
                w.one(Kind::Accessor, semantic, accessor);
            }
        });
    }

    fn number(&mut self, kind: Kind, value: &mut Value) {
        let Some(old) = value.as_u64().and_then(|v| u32::try_from(v).ok()) else {
            return;
        };
        let mut index = old;
        (self.visit)(kind, &mut index, &self.path);
        if index != old {
            *value = index.into();
        }
    }

    fn field(&mut self, kind: Kind, object: &mut Value, name: &str) {
        if let Some(value) = object.get_mut(name) {
            self.under(name, |w| w.number(kind, value));
        }
    }

    fn each(&mut self, value: &mut Value, name: &str, mut run: impl FnMut(&mut Self, &mut Value)) {
        let Some(value) = value.get_mut(name) else {
            return;
        };
        self.under(name, |w| match value {
            Value::Array(items) => {
                for (position, item) in items.iter_mut().enumerate() {
                    w.under(position, |w| run(w, item));
                }
            }
            Value::Object(items) => {
                for (key, item) in items.iter_mut() {
                    w.under(key.as_str(), |w| run(w, item));
                }
            }
            _ => {}
        });
    }

    fn extension(
        &mut self,
        extensions: &mut Object,
        name: &str,
        run: impl FnOnce(&mut Self, &mut Value),
    ) {
        if let Some(payload) = extensions.get_mut(name) {
            self.under("extensions", |w| w.under(name, |w| run(w, payload)));
        }
    }

    fn texture_info(&mut self, name: &str, info: &mut Option<TextureInfo>) {
        if let Some(info) = info {
            self.under(name, |w| w.one(Kind::Texture, "index", &mut info.index));
        }
    }

    /// XMP packets can hang off any object.
    fn xmp(&mut self, extensions: &mut Object) {
        self.extension(extensions, "KHR_xmp_json_ld", |w, payload| {
            w.field(Kind::XmpPacket, payload, "packet");
        });
    }

    fn root(&mut self, document: &mut Document) {
        self.optional(Kind::Scene, "scene", &mut document.scene);
        self.under("asset", |w| w.xmp(&mut document.asset.extensions));
        self.extension(
            &mut document.extensions,
            "EXT_lights_image_based",
            |w, payload| {
                w.each(payload, "lights", |w, light| {
                    w.each(light, "specularImages", |w, mip| {
                        if let Value::Array(faces) = mip {
                            for (position, face) in faces.iter_mut().enumerate() {
                                w.under(position, |w| w.number(Kind::Image, face));
                            }
                        }
                    });
                });
            },
        );
        self.extension(&mut document.extensions, "EXT_lights_ies", |w, payload| {
            w.each(payload, "lights", |w, light| {
                w.field(Kind::BufferView, light, "bufferView");
            });
        });
    }

    fn scene(&mut self, scene: &mut Scene) {
        self.list(Kind::Node, "nodes", &mut scene.nodes);
        self.extension(
            &mut scene.extensions,
            "EXT_lights_image_based",
            |w, payload| {
                w.field(Kind::ImageBasedLight, payload, "light");
            },
        );
    }

    fn lod(&mut self, kind: Kind, extensions: &mut Object) {
        self.extension(extensions, "MSFT_lod", |w, payload| {
            w.each(payload, "ids", |w, id| w.number(kind, id));
        });
    }

    fn node(&mut self, node: &mut Node) {
        self.list(Kind::Node, "children", &mut node.children);
        self.optional(Kind::Camera, "camera", &mut node.camera);
        self.optional(Kind::Mesh, "mesh", &mut node.mesh);
        self.optional(Kind::Skin, "skin", &mut node.skin);
        self.extension(&mut node.extensions, "KHR_lights_punctual", |w, payload| {
            w.field(Kind::Light, payload, "light");
        });
        self.extension(&mut node.extensions, "EXT_lights_ies", |w, payload| {
            w.field(Kind::LightProfile, payload, "light");
        });
        self.extension(
            &mut node.extensions,
            "EXT_mesh_gpu_instancing",
            |w, payload| {
                w.each(payload, "attributes", |w, a| w.number(Kind::Accessor, a));
            },
        );
        self.lod(Kind::Node, &mut node.extensions);
    }

    fn mesh(&mut self, mesh: &mut Mesh) {
        self.under("primitives", |w| {
            for (position, primitive) in mesh.primitives.iter_mut().enumerate() {
                w.under(position, |w| w.primitive(primitive));
            }
        });
    }

    fn primitive(&mut self, primitive: &mut Primitive) {
        self.attributes("attributes", &mut primitive.attributes);
        self.optional(Kind::Accessor, "indices", &mut primitive.indices);
        self.optional(Kind::Material, "material", &mut primitive.material);
        self.under("targets", |w| {
            for (position, target) in primitive.targets.iter_mut().enumerate() {
                w.attributes(&position.to_string(), target);
            }
        });
        let extensions = &mut primitive.extensions;
        self.extension(extensions, "KHR_draco_mesh_compression", |w, payload| {
            w.field(Kind::BufferView, payload, "bufferView");
        });
        self.extension(extensions, "KHR_materials_variants", |w, payload| {
            w.each(payload, "mappings", |w, mapping| {
                w.field(Kind::Material, mapping, "material");
                w.each(mapping, "variants", |w, v| w.number(Kind::Variant, v));
            });
        });
        self.extension(extensions, "CESIUM_primitive_outline", |w, payload| {
            w.field(Kind::Accessor, payload, "indices");
        });
    }

    fn material(&mut self, material: &mut Material) {
        if let Some(pbr) = &mut material.pbr_metallic_roughness {
            self.under("pbrMetallicRoughness", |w| {
                w.texture_info("baseColorTexture", &mut pbr.base_color_texture);
                w.texture_info(
                    "metallicRoughnessTexture",
                    &mut pbr.metallic_roughness_texture,
                );
            });
        }
        self.texture_info("normalTexture", &mut material.normal_texture);
        self.texture_info("occlusionTexture", &mut material.occlusion_texture);
        self.texture_info("emissiveTexture", &mut material.emissive_texture);
        self.lod(Kind::Material, &mut material.extensions);
        // Every ratified material extension names its textures `*Texture`.
        for (name, payload) in material.extensions.iter_mut() {
            if !name.starts_with("KHR_materials_") && !name.starts_with("MSFT_packing_") {
                continue;
            }
            let Value::Object(fields) = payload else {
                continue;
            };
            for (field, info) in fields.iter_mut() {
                if field.ends_with("Texture") {
                    self.under("extensions", |w| {
                        w.under(name.as_str(), |w| {
                            w.under(field.as_str(), |w| w.field(Kind::Texture, info, "index"));
                        });
                    });
                }
            }
        }
    }

    fn texture(&mut self, texture: &mut Texture) {
        self.optional(Kind::Sampler, "sampler", &mut texture.sampler);
        self.optional(Kind::Image, "source", &mut texture.source);
        for name in TEXTURE_SOURCES {
            self.extension(&mut texture.extensions, name, |w, payload| {
                w.field(Kind::Image, payload, "source");
            });
        }
    }

    fn image(&mut self, image: &mut Image) {
        self.optional(Kind::BufferView, "bufferView", &mut image.buffer_view);
    }

    fn skin(&mut self, skin: &mut Skin) {
        self.optional(
            Kind::Accessor,
            "inverseBindMatrices",
            &mut skin.inverse_bind_matrices,
        );
        self.optional(Kind::Node, "skeleton", &mut skin.skeleton);
        self.list(Kind::Node, "joints", &mut skin.joints);
    }

    fn animation(&mut self, animation: &mut Animation) {
        self.under("channels", |w| {
            for (position, channel) in animation.channels.iter_mut().enumerate() {
                w.under(position, |w| {
                    w.under("target", |w| {
                        w.optional(Kind::Node, "node", &mut channel.target.node);
                        w.extension(
                            &mut channel.target.extensions,
                            "KHR_animation_pointer",
                            |w, payload| {
                                if let Some(Value::String(pointer)) = payload.get_mut("pointer") {
                                    w.under("pointer", |w| w.pointer(pointer));
                                }
                            },
                        );
                    });
                });
            }
        });
        self.under("samplers", |w| {
            for (position, sampler) in animation.samplers.iter_mut().enumerate() {
                w.under(position, |w| {
                    w.one(Kind::Accessor, "input", &mut sampler.input);
                    w.one(Kind::Accessor, "output", &mut sampler.output);
                });
            }
        });
    }

    /// `KHR_animation_pointer`: the index is a segment of a JSON pointer.
    fn pointer(&mut self, pointer: &mut String) {
        let segments: Vec<&str> = pointer.split('/').collect();
        let (kind, position) = match segments.as_slice() {
            ["", "extensions", extension, array, _, ..] => {
                let Some((kind, ..)) = Kind::NESTED
                    .iter()
                    .find(|(_, name, list)| name == extension && list == array)
                else {
                    return;
                };
                (*kind, 4)
            }
            ["", array, _, ..] => {
                let Some(kind) = Kind::CORE.iter().find(|kind| kind.array() == *array) else {
                    return;
                };
                (*kind, 2)
            }
            _ => return,
        };
        let Ok(old) = segments[position].parse::<u32>() else {
            return;
        };
        let mut index = old;
        (self.visit)(kind, &mut index, &self.path);
        if index != old {
            let number = index.to_string();
            let mut segments = segments;
            segments[position] = &number;
            *pointer = segments.join("/");
        }
    }

    fn accessor(&mut self, accessor: &mut Accessor) {
        self.optional(Kind::BufferView, "bufferView", &mut accessor.buffer_view);
        if let Some(sparse) = &mut accessor.sparse {
            self.under("sparse", |w| {
                w.under("indices", |w| {
                    w.one(
                        Kind::BufferView,
                        "bufferView",
                        &mut sparse.indices.buffer_view,
                    );
                });
                w.under("values", |w| {
                    w.one(
                        Kind::BufferView,
                        "bufferView",
                        &mut sparse.values.buffer_view,
                    );
                });
            });
        }
    }

    fn buffer_view(&mut self, view: &mut BufferView) {
        self.one(Kind::Buffer, "buffer", &mut view.buffer);
        for name in MESHOPT_EXTENSIONS {
            self.extension(&mut view.extensions, name, |w, payload| {
                w.field(Kind::Buffer, payload, "buffer");
            });
        }
    }

    fn object(&mut self, document: &mut Document, kind: Kind, index: usize) {
        self.under(kind.array(), |w| {
            w.under(index, |w| {
                macro_rules! walk {
                    ($array:ident $(, $method:ident)?) => {
                        if let Some(item) = document.$array.get_mut(index) {
                            $(w.$method(item);)?
                            w.xmp(&mut item.extensions);
                        }
                    };
                }
                match kind {
                    Kind::Scene => walk!(scenes, scene),
                    Kind::Node => walk!(nodes, node),
                    Kind::Mesh => walk!(meshes, mesh),
                    Kind::Material => walk!(materials, material),
                    Kind::Texture => walk!(textures, texture),
                    Kind::Image => walk!(images, image),
                    Kind::Sampler => walk!(samplers),
                    Kind::Skin => walk!(skins, skin),
                    Kind::Animation => walk!(animations, animation),
                    Kind::Camera => walk!(cameras),
                    Kind::Accessor => walk!(accessors, accessor),
                    Kind::BufferView => walk!(buffer_views, buffer_view),
                    Kind::Buffer => walk!(buffers),
                    _ => {}
                }
            });
        });
    }
}

/// The two names of the meshopt compression extension.
pub(crate) const MESHOPT_EXTENSIONS: [&str; 2] =
    ["EXT_meshopt_compression", "KHR_meshopt_compression"];

impl Document {
    /// Calls `visit` with the kind, the value and the JSON pointer of every
    /// index in the document. Writing to the value rewrites the document.
    ///
    /// Indices inside extensions the crate does not know are not reported;
    /// [`Document::unknown_index_extensions`] lists those.
    pub fn visit_refs(&mut self, visit: &mut dyn FnMut(Kind, &mut u32, &str)) {
        let mut walker = Walker {
            path: String::new(),
            visit,
        };
        walker.root(self);
        for kind in Kind::CORE {
            for index in 0..self.count(kind) {
                walker.object(self, kind, index);
            }
        }
    }

    /// [`Document::visit_refs`] for the references held by one object, or by
    /// the root when `object` is `None`.
    pub(crate) fn visit_refs_of(
        &mut self,
        object: Option<(Kind, usize)>,
        visit: &mut dyn FnMut(Kind, &mut u32, &str),
    ) {
        let mut walker = Walker {
            path: String::new(),
            visit,
        };
        match object {
            None => walker.root(self),
            Some((kind, index)) => walker.object(self, kind, index),
        }
    }

    /// Number of objects of a kind.
    pub fn count(&self, kind: Kind) -> usize {
        match kind {
            Kind::Scene => self.scenes.len(),
            Kind::Node => self.nodes.len(),
            Kind::Mesh => self.meshes.len(),
            Kind::Material => self.materials.len(),
            Kind::Texture => self.textures.len(),
            Kind::Image => self.images.len(),
            Kind::Sampler => self.samplers.len(),
            Kind::Skin => self.skins.len(),
            Kind::Animation => self.animations.len(),
            Kind::Camera => self.cameras.len(),
            Kind::Accessor => self.accessors.len(),
            Kind::BufferView => self.buffer_views.len(),
            Kind::Buffer => self.buffers.len(),
            Kind::Light
            | Kind::Variant
            | Kind::ImageBasedLight
            | Kind::LightProfile
            | Kind::XmpPacket => Kind::NESTED
                .iter()
                .find(|(nested, ..)| *nested == kind)
                .and_then(|(_, name, array)| self.extensions.get(*name)?.get(*array)?.as_array())
                .map_or(0, Vec::len),
        }
    }

    /// Calls `visit` with every `extensions` object of the document and the
    /// JSON pointer of its owner.
    pub fn visit_extensions(&mut self, visit: &mut dyn FnMut(&mut Object, &str)) {
        fn info(
            info: &mut Option<TextureInfo>,
            path: &str,
            name: &str,
            visit: &mut dyn FnMut(&mut Object, &str),
        ) {
            if let Some(info) = info {
                visit(&mut info.extensions, &format!("{path}/{name}"));
            }
        }
        visit(&mut self.extensions, "");
        visit(&mut self.asset.extensions, "/asset");
        macro_rules! all {
            ($($array:ident $name:literal),*) => {$(
                for (index, item) in self.$array.iter_mut().enumerate() {
                    visit(&mut item.extensions, &format!(concat!("/", $name, "/{}"), index));
                }
            )*};
        }
        all!(scenes "scenes", nodes "nodes", meshes "meshes", materials "materials",
             textures "textures", images "images", samplers "samplers", skins "skins",
             animations "animations", cameras "cameras", accessors "accessors",
             buffer_views "bufferViews", buffers "buffers");
        for (m, mesh) in self.meshes.iter_mut().enumerate() {
            for (p, primitive) in mesh.primitives.iter_mut().enumerate() {
                visit(
                    &mut primitive.extensions,
                    &format!("/meshes/{m}/primitives/{p}"),
                );
            }
        }
        for (m, material) in self.materials.iter_mut().enumerate() {
            let path = format!("/materials/{m}");
            if let Some(pbr) = &mut material.pbr_metallic_roughness {
                let path = format!("{path}/pbrMetallicRoughness");
                visit(&mut pbr.extensions, &path);
                info(
                    &mut pbr.base_color_texture,
                    &path,
                    "baseColorTexture",
                    visit,
                );
                info(
                    &mut pbr.metallic_roughness_texture,
                    &path,
                    "metallicRoughnessTexture",
                    visit,
                );
            }
            info(&mut material.normal_texture, &path, "normalTexture", visit);
            info(
                &mut material.occlusion_texture,
                &path,
                "occlusionTexture",
                visit,
            );
            info(
                &mut material.emissive_texture,
                &path,
                "emissiveTexture",
                visit,
            );
            // Texture infos inside material extensions carry their own extensions.
            for (name, payload) in material.extensions.iter_mut() {
                let Value::Object(fields) = payload else {
                    continue;
                };
                for (field, value) in fields.iter_mut() {
                    if let Some(Value::Object(nested)) = value.get_mut("extensions") {
                        visit(nested, &format!("{path}/extensions/{name}/{field}"));
                    }
                }
            }
        }
        for (a, animation) in self.animations.iter_mut().enumerate() {
            for (c, channel) in animation.channels.iter_mut().enumerate() {
                let path = format!("/animations/{a}/channels/{c}");
                visit(&mut channel.extensions, &path);
                visit(&mut channel.target.extensions, &format!("{path}/target"));
            }
            for (s, sampler) in animation.samplers.iter_mut().enumerate() {
                visit(
                    &mut sampler.extensions,
                    &format!("/animations/{a}/samplers/{s}"),
                );
            }
        }
        for (a, accessor) in self.accessors.iter_mut().enumerate() {
            if let Some(sparse) = &mut accessor.sparse {
                let path = format!("/accessors/{a}/sparse");
                visit(&mut sparse.extensions, &path);
                visit(&mut sparse.indices.extensions, &format!("{path}/indices"));
                visit(&mut sparse.values.extensions, &format!("{path}/values"));
            }
        }
        for (c, camera) in self.cameras.iter_mut().enumerate() {
            if let Some(projection) = &mut camera.perspective {
                visit(
                    &mut projection.extensions,
                    &format!("/cameras/{c}/perspective"),
                );
            }
            if let Some(projection) = &mut camera.orthographic {
                visit(
                    &mut projection.extensions,
                    &format!("/cameras/{c}/orthographic"),
                );
            }
        }
    }

    /// Extensions this crate does not know whose payload contains integers,
    /// so they may hold object indices. Operations that renumber objects
    /// refuse a document that has any.
    pub fn unknown_index_extensions(&self) -> Vec<String> {
        fn has_integer(value: &Value) -> bool {
            match value {
                Value::Number(number) => number
                    .as_f64()
                    .is_some_and(|value| value >= 0.0 && value.fract() == 0.0),
                Value::Array(items) => items.iter().any(has_integer),
                Value::Object(items) => items.values().any(has_integer),
                // JSON pointers, as in KHR_animation_pointer and KHR_interactivity.
                Value::String(text) => {
                    text.starts_with('/') && text.split('/').any(|part| part.parse::<u32>().is_ok())
                }
                _ => false,
            }
        }
        self.unknown_extensions(&has_integer)
    }

    /// The place of the first index that points at nothing.
    pub(crate) fn dangling_index(&mut self) -> Option<String> {
        let kinds = Kind::CORE.into_iter().chain(Kind::NESTED.map(|n| n.0));
        let counts: BTreeMap<Kind, usize> = kinds.map(|kind| (kind, self.count(kind))).collect();
        let mut found = None;
        self.visit_refs(&mut |kind, index, pointer| {
            let count = counts.get(&kind).copied().unwrap_or(usize::MAX);
            if found.is_none() && *index as usize >= count {
                found = Some(pointer.to_owned());
            }
        });
        found
    }

    /// Unknown extensions that name a buffer themselves, as compression
    /// schemes do, and so depend on where the bytes of that buffer are.
    pub(crate) fn unknown_buffer_extensions(&self) -> Vec<String> {
        fn names_buffer(value: &Value) -> bool {
            match value {
                Value::Array(items) => items.iter().any(names_buffer),
                Value::Object(items) => items
                    .iter()
                    .any(|(name, value)| name == "buffer" && value.is_u64() || names_buffer(value)),
                _ => false,
            }
        }
        self.unknown_extensions(&names_buffer)
    }

    fn unknown_extensions(&self, matters: &dyn Fn(&Value) -> bool) -> Vec<String> {
        let mut found = std::collections::BTreeSet::new();
        // The visitor needs `&mut`; extensions are only read here.
        self.clone().visit_extensions(&mut |extensions, _| {
            nested_extensions(extensions, &mut |name, payload| {
                if !KNOWN_EXTENSIONS.contains(&name) && matters(payload) {
                    found.insert(name.to_owned());
                }
            });
        });
        found.into_iter().collect()
    }
}

/// Calls `visit` for each extension and for the extensions inside its
/// payload, such as those of a light in `KHR_lights_punctual`.
pub(crate) fn nested_extensions(extensions: &Object, visit: &mut dyn FnMut(&str, &Value)) {
    fn inside(value: &Value, visit: &mut dyn FnMut(&str, &Value)) {
        match value {
            Value::Array(items) => items.iter().for_each(|item| inside(item, visit)),
            Value::Object(items) => {
                for (name, item) in items {
                    match item {
                        Value::Object(nested) if name == "extensions" => {
                            nested_extensions(nested, visit);
                        }
                        _ if name == "extras" => {}
                        _ => inside(item, visit),
                    }
                }
            }
            _ => {}
        }
    }
    for (name, payload) in extensions {
        visit(name, payload);
        inside(payload, visit);
    }
}
