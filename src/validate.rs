//! Validation against the glTF 2.0 specification.
//!
//! Issue codes are those of the Khronos glTF validator, so reports can be
//! compared. Codes without a Khronos counterpart start with `KIT_`.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;

use serde::Serialize;
use serde_json::Value;

use crate::accessor::{component_bounds, Budget, Format};
use crate::asset::{placeholders, sniff_image, Asset, Limits, Resolver};
use crate::image::image_size;
use crate::model::*;
use crate::refs::{Kind, KNOWN_EXTENSIONS, MESHOPT_EXTENSIONS};
use crate::Error;

/// How serious an issue is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The file breaks the specification.
    Error,
    /// Allowed, but probably not what the author meant.
    Warning,
    /// Worth knowing.
    Information,
    /// A possible improvement.
    Hint,
}

/// One finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Issue {
    /// How serious it is.
    pub severity: Severity,
    /// Stable identifier, as in the Khronos validator.
    pub code: &'static str,
    /// What is wrong, with the values involved.
    pub message: String,
    /// JSON pointer to the object.
    pub pointer: String,
}

impl fmt::Display for Issue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Information => "info",
            Severity::Hint => "hint",
        };
        write!(f, "{severity}: {} [{}]", self.message, self.code)?;
        if !self.pointer.is_empty() {
            write!(f, " at {}", self.pointer)?;
        }
        Ok(())
    }
}

/// Everything validation found, most serious first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    /// The findings.
    pub issues: Vec<Issue>,
}

impl Report {
    /// Whether there are no errors.
    pub fn is_valid(&self) -> bool {
        self.count(Severity::Error) == 0
    }
    /// Number of findings of a severity.
    pub fn count(&self, severity: Severity) -> usize {
        self.issues
            .iter()
            .filter(|issue| issue.severity == severity)
            .count()
    }

    fn add(&mut self, code: &'static str, pointer: impl Into<String>, message: impl Into<String>) {
        self.issues.push(Issue {
            severity: severity(code),
            code,
            message: message.into(),
            pointer: pointer.into(),
        });
    }

    fn sorted(mut self) -> Self {
        self.issues.sort_by_key(|issue| issue.severity);
        self
    }
}

fn severity(code: &str) -> Severity {
    match code {
        "UNEXPECTED_PROPERTY"
        | "VALUE_NOT_IN_LIST"
        | "ANIMATION_CHANNEL_TARGET_NODE_SKIN"
        | "CAMERA_XMAG_YMAG_NEGATIVE"
        | "CAMERA_YFOV_GEQUAL_PI"
        | "MATERIAL_ALPHA_CUTOFF_INVALID_MODE"
        | "MESH_PRIMITIVE_NO_POSITION"
        | "MESH_PRIMITIVE_TANGENT_WITHOUT_NORMAL"
        | "MESH_PRIMITIVE_INCOMPATIBLE_MODE"
        | "MESH_PRIMITIVE_GENERATED_TANGENT_SPACE"
        | "NODE_SKINNED_MESH_LOCAL_TRANSFORMS"
        | "NODE_SKINNED_MESH_NON_ROOT"
        | "NODE_SKINNED_MESH_WITHOUT_SKIN"
        | "NON_RELATIVE_URI"
        | "UNKNOWN_ASSET_MINOR_VERSION"
        | "ACCESSOR_JOINTS_USED_ZERO_WEIGHT"
        | "BUFFER_GLB_CHUNK_TOO_BIG"
        | "DATA_URI_GLB"
        | "IMAGE_UNRECOGNIZED_FORMAT"
        | "GLB_UNKNOWN_CHUNK_TYPE"
        | "GLB_EXTRA_DATA"
        | "KIT_COMPRESSED_BOUNDS" => Severity::Warning,
        "NODE_EMPTY"
        | "NODE_MATRIX_DEFAULT"
        | "UNSUPPORTED_EXTENSION"
        | "UNUSED_MESH_TANGENT"
        | "UNUSED_OBJECT"
        | "ACCESSOR_INDEX_TRIANGLE_DEGENERATE"
        | "IMAGE_NPOT_DIMENSIONS"
        | "URI_GLB" => Severity::Information,
        "BUFFER_VIEW_TARGET_MISSING" => Severity::Hint,
        _ => Severity::Error,
    }
}

/// Validates a file from memory, container included. A file that cannot be
/// loaded gets a report with the reason instead of an error.
pub fn validate_slice(bytes: &[u8], files: &dyn Resolver, limits: Limits) -> Report {
    let mut report = Report::default();
    let is_glb = bytes.starts_with(b"glTF");
    if is_glb && !container(bytes, &mut report) {
        return report.sorted();
    }
    match Asset::from_slice_with(bytes, files, limits) {
        Ok(asset) => {
            if is_glb {
                for (index, buffer) in asset.document.buffers.iter().enumerate() {
                    if let Some(uri) = &buffer.uri {
                        embedded(uri, &format!("/buffers/{index}/uri"), &mut report);
                    }
                }
                for (index, image) in asset.document.images.iter().enumerate() {
                    if let Some(uri) = &image.uri {
                        embedded(uri, &format!("/images/{index}/uri"), &mut report);
                    }
                }
            }
            // Loading drops empty arrays and nulls, which glTF does not allow.
            let json = crate::asset::json_of(bytes).unwrap_or_default();
            if let Ok(json) = serde_json::from_slice(json) {
                let mut nulls = Vec::new();
                dropped(&json, &mut String::new(), &mut nulls, &mut report);
                // A null that is still there is in a property glTF does not have.
                let kept = (!nulls.is_empty()).then(|| serde_json::to_value(&asset.document));
                if let Some(Ok(kept)) = kept {
                    nulls.retain(|pointer| kept.pointer(pointer).is_none());
                }
                for pointer in nulls {
                    report.add("TYPE_MISMATCH", pointer, "must not be null");
                }
            }
            report.issues.extend(asset.validate().issues);
        }
        Err(Error::Json(error)) => {
            let code = match error.classify() {
                serde_json::error::Category::Data => {
                    if error.to_string().starts_with("missing field") {
                        "UNDEFINED_PROPERTY"
                    } else {
                        "TYPE_MISMATCH"
                    }
                }
                _ => "INVALID_JSON",
            };
            report.add(code, "", error.to_string());
        }
        Err(error @ (Error::Io(..) | Error::Uri(..))) => {
            report.add("IO_ERROR", "", error.to_string());
        }
        Err(Error::Invalid(message)) if message.contains("bytes but has") => {
            report.add("BUFFER_BYTE_LENGTH_MISMATCH", "/buffers", message);
        }
        Err(error) => report.add("KIT_LOAD_FAILED", "", error.to_string()),
    }
    report.sorted()
}

/// Reports empty arrays and collects the pointers of nulls.
fn dropped(value: &Value, path: &mut String, nulls: &mut Vec<String>, report: &mut Report) {
    let length = path.len();
    match value {
        Value::Null => nulls.push(path.clone()),
        Value::Array(items) if items.is_empty() => {
            // The required arrays are reported by their own checks.
            let known = ["/primitives", "/channels", "/samplers", "/joints"];
            let root = path.matches('/').count() == 1;
            if root || !known.iter().any(|name| path.ends_with(name)) {
                report.add("EMPTY_ENTITY", path.as_str(), "must not be empty");
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                path.push_str(&format!("/{index}"));
                dropped(item, path, nulls, report);
                path.truncate(length);
            }
        }
        Value::Object(items) => {
            for (name, item) in items {
                if name != "extras" && (name != "extensions" || item.is_null()) {
                    path.push('/');
                    path.push_str(&name.replace('~', "~0").replace('/', "~1"));
                    dropped(item, path, nulls, report);
                    path.truncate(length);
                }
            }
        }
        _ => {}
    }
}

fn embedded(uri: &str, pointer: &str, report: &mut Report) {
    if uri.starts_with("data:") {
        report.add("DATA_URI_GLB", pointer, "a data URI is used in a GLB file");
    } else {
        report.add("URI_GLB", pointer, "the GLB file is not self-contained");
    }
}

/// Checks the GLB framing. Returns whether loading can go on.
fn container(bytes: &[u8], report: &mut Report) -> bool {
    let word = |at: usize| {
        bytes
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let (Some(version), Some(length)) = (word(4), word(8)) else {
        report.add("GLB_UNEXPECTED_END_OF_HEADER", "", "truncated GLB header");
        return false;
    };
    if version != 2 {
        report.add(
            "GLB_INVALID_VERSION",
            "",
            format!("GLB version {version} is not 2"),
        );
        return false;
    }
    let length = length as usize;
    if length < bytes.len() {
        report.add(
            "GLB_EXTRA_DATA",
            "",
            format!("{} bytes follow the GLB data", bytes.len() - length),
        );
    } else if length > bytes.len() {
        report.add(
            "GLB_LENGTH_MISMATCH",
            "",
            format!(
                "the header declares {length} bytes, the file has {}",
                bytes.len()
            ),
        );
        return false;
    }
    let mut at = 12;
    let mut seen = BTreeSet::new();
    let mut position = 0;
    while at < length {
        let (Some(size), Some(kind)) = (word(at), word(at + 4)) else {
            report.add(
                "GLB_UNEXPECTED_END_OF_CHUNK_HEADER",
                "",
                "truncated chunk header",
            );
            return false;
        };
        let size = size as usize;
        let name = format!("0x{kind:08x}");
        if at + 8 + size > length {
            report.add(
                "GLB_CHUNK_TOO_BIG",
                "",
                format!("chunk {name} ({size} bytes) does not fit the file"),
            );
            return false;
        }
        if !size.is_multiple_of(4) {
            report.add(
                "GLB_CHUNK_LENGTH_UNALIGNED",
                "",
                format!("the length of chunk {name} is not a multiple of 4"),
            );
        }
        let (json, bin) = (kind == 0x4e4f_534a, kind == 0x004e_4942);
        if position == 0 && !json {
            report.add(
                "GLB_UNEXPECTED_FIRST_CHUNK",
                "",
                format!("the first chunk is {name}, not JSON"),
            );
            return false;
        }
        if (json || bin) && !seen.insert(kind) {
            report.add(
                "GLB_DUPLICATE_CHUNK",
                "",
                format!("chunk {name} appears twice"),
            );
        } else if bin && position != 1 {
            report.add(
                "GLB_UNEXPECTED_BIN_CHUNK",
                "",
                "the BIN chunk is not the second chunk",
            );
        } else if !json && !bin {
            report.add(
                "GLB_UNKNOWN_CHUNK_TYPE",
                "",
                format!("chunk type {name} is not defined"),
            );
        }
        if size == 0 && json {
            report.add("GLB_EMPTY_CHUNK", "", "the JSON chunk is empty");
        }
        position += 1;
        at += 8 + size.next_multiple_of(4);
    }
    true
}

/// How a mesh or animation uses an accessor.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Usage {
    Indices,
    Attribute,
    InverseBind,
    AnimationInput,
    AnimationOutput,
}

impl Usage {
    const fn name(self) -> &'static str {
        match self {
            Self::Indices => "PrimitiveIndices",
            Self::Attribute => "VertexAttribute",
            Self::InverseBind => "IBM",
            Self::AnimationInput => "AnimationInput",
            Self::AnimationOutput => "AnimationOutput",
        }
    }
}

struct Validator<'a> {
    asset: &'a Asset,
    doc: &'a Document,
    report: Report,
    usage: HashMap<usize, Usage>,
    parents: Vec<Option<usize>>,
    /// `None` until the nodes are checked, and when they form a loop.
    tree: Option<Tree>,
    /// The `TEXCOORD_n` sets each material reads.
    texcoords: HashMap<usize, BTreeSet<u32>>,
    quantized: bool,
    pointer_animation: bool,
}

/// The node hierarchy, numbered so that the descendants of a node have the
/// numbers from its own to its last.
struct Tree {
    number: Vec<usize>,
    last: Vec<usize>,
    root: Vec<usize>,
}

impl Tree {
    /// The hierarchy, or a node that is its own ancestor.
    fn new(parents: &[Option<usize>]) -> Result<Self, usize> {
        let mut children = vec![Vec::new(); parents.len()];
        let mut stack = Vec::new();
        for (node, parent) in parents.iter().enumerate() {
            match parent {
                Some(parent) => children[*parent].push(node),
                None => stack.push(node),
            }
        }
        let mut order = Vec::with_capacity(parents.len());
        let mut root: Vec<usize> = (0..parents.len()).collect();
        while let Some(node) = stack.pop() {
            if let Some(parent) = parents[node] {
                root[node] = root[parent];
            }
            order.push(node);
            stack.append(&mut children[node]);
        }
        let mut number = vec![usize::MAX; parents.len()];
        for (position, node) in order.iter().enumerate() {
            number[*node] = position;
        }
        if let Some(lost) = number.iter().position(|number| *number == usize::MAX) {
            // Nodes no root leads to are on a loop or below one.
            let mut node = lost;
            for _ in 0..parents.len() {
                node = parents[node].unwrap_or(node);
            }
            return Err(node);
        }
        let mut last = number.clone();
        for node in order.iter().rev() {
            if let Some(parent) = parents[*node] {
                last[parent] = last[parent].max(last[*node]);
            }
        }
        Ok(Self { number, last, root })
    }
}

/// Tolerances of the Khronos validator: they accept unit vectors stored as
/// normalized bytes.
const UNIT_VEC3: f32 = 0.00674;
const UNIT_VEC4: f32 = 0.00769;

impl Asset {
    /// Checks the document and its data. References are checked first; when
    /// one is broken, checks that would follow it are skipped.
    pub fn validate(&self) -> Report {
        let mut validator = Validator {
            asset: self,
            doc: &self.document,
            report: Report::default(),
            usage: HashMap::new(),
            parents: vec![None; self.document.nodes.len()],
            tree: None,
            texcoords: HashMap::new(),
            quantized: uses(&self.document, "KHR_mesh_quantization"),
            pointer_animation: uses(&self.document, "KHR_animation_pointer"),
        };
        validator.properties();
        validator.extensions();
        validator.references();
        if validator
            .report
            .issues
            .iter()
            .any(|issue| issue.code == "UNRESOLVED_REFERENCE")
        {
            return validator.report.sorted();
        }
        validator.buffers();
        validator.accessors();
        validator.nodes();
        validator.meshes();
        validator.skins();
        validator.animations();
        validator.images();
        let layout_ok = validator.report.is_valid();
        let usage = std::mem::take(&mut validator.usage);
        let mut report = validator.report;
        if self.is_compressed() {
            // Data checks need the decoded data, and decoding needs a sound layout.
            if layout_ok {
                match self.decoded() {
                    Ok(decoded) => {
                        let mut found = Report::default();
                        decoded.data(&mut found, None);
                        // Lossy compression moves values after the bounds were
                        // written; readers of such files accept that.
                        let bounds = |issue: &Issue| {
                            matches!(
                                issue.code,
                                "ACCESSOR_MIN_MISMATCH"
                                    | "ACCESSOR_MAX_MISMATCH"
                                    | "ACCESSOR_ELEMENT_OUT_OF_MIN_BOUND"
                                    | "ACCESSOR_ELEMENT_OUT_OF_MAX_BOUND"
                            )
                        };
                        let off = found.issues.iter().filter(|issue| bounds(issue)).count();
                        found.issues.retain(|issue| !bounds(issue));
                        report.issues.append(&mut found.issues);
                        if off > 0 {
                            report.add(
                                "KIT_COMPRESSED_BOUNDS",
                                "/accessors",
                                format!("{off} bounds differ from the decompressed data"),
                            );
                        }
                    }
                    Err(error) => {
                        report.add("KIT_DECOMPRESSION_FAILED", "", error.to_string());
                    }
                }
            }
        } else {
            self.data(&mut report, Some(usage));
        }
        report.sorted()
    }
}

/// Reports references an extension must make and does not. Broken ones cannot
/// be followed, so nothing else would notice.
fn extension_references(name: &str, payload: &Value, at: &str, report: &mut Report) {
    if !payload.is_object() {
        report.add("TYPE_MISMATCH", at, "must be an object");
        return;
    }
    let mut required = |payload: &Value, field: &str, at: &str| match payload.get(field) {
        None => report.add(
            "UNDEFINED_PROPERTY",
            at,
            format!("'{field}' must be defined"),
        ),
        Some(value) if value.as_u64().is_none() => report.add(
            "TYPE_MISMATCH",
            format!("{at}/{field}"),
            format!("{value} is not an index"),
        ),
        Some(_) => {}
    };
    let root = at.starts_with("/extensions/");
    match name {
        "KHR_lights_punctual" if !root => required(payload, "light", at),
        "KHR_xmp_json_ld" if !root => required(payload, "packet", at),
        "KHR_draco_mesh_compression" => required(payload, "bufferView", at),
        "KHR_animation_pointer" => match payload.get("pointer").map(Value::as_str) {
            None => report.add("UNDEFINED_PROPERTY", at, "'pointer' must be defined"),
            Some(Some(pointer)) if pointer.starts_with('/') => {}
            Some(_) => report.add(
                "PATTERN_MISMATCH",
                format!("{at}/pointer"),
                "must be a JSON pointer",
            ),
        },
        _ if name.starts_with("KHR_materials_") || name.starts_with("MSFT_packing_") => {
            for (field, info) in payload.as_object().into_iter().flatten() {
                if field.ends_with("Texture") {
                    required(info, "index", &format!("{at}/{field}"));
                }
            }
        }
        _ => {}
    }
}

fn uses(document: &Document, name: &str) -> bool {
    document.extensions_used.iter().any(|used| used == name)
}

impl Validator<'_> {
    fn add(&mut self, code: &'static str, pointer: impl Into<String>, message: impl Into<String>) {
        self.report.add(code, pointer, message);
    }

    fn range(&mut self, value: Option<f64>, min: f64, max: f64, pointer: String) {
        if let Some(value) = value {
            if !(min..=max).contains(&value) {
                self.add(
                    "VALUE_NOT_IN_RANGE",
                    pointer,
                    format!("{value} is out of range"),
                );
            }
        }
    }

    fn listed(&mut self, value: Option<u32>, allowed: &[u32], pointer: String) {
        if let Some(value) = value {
            if !allowed.contains(&value) {
                self.add(
                    "VALUE_NOT_IN_LIST",
                    pointer,
                    format!("{value} is not one of {allowed:?}"),
                );
            }
        }
    }

    fn unique<T: Ord + Copy>(&mut self, items: &[T], pointer: &str) {
        let mut seen = BTreeSet::new();
        for (position, item) in items.iter().enumerate() {
            if !seen.insert(*item) {
                self.add(
                    "DUPLICATE_ELEMENTS",
                    format!("{pointer}/{position}"),
                    "duplicate element",
                );
            }
        }
    }

    fn unexpected(&mut self, other: &Object, pointer: &str) {
        for name in other.keys() {
            self.add(
                "UNEXPECTED_PROPERTY",
                format!("{pointer}/{name}"),
                format!("'{name}' is not a glTF property"),
            );
        }
    }

    fn empty(&mut self, is_empty: bool, pointer: String) {
        if is_empty {
            self.add("EMPTY_ENTITY", pointer, "must not be empty");
        }
    }

    /// What the JSON schema says about single values.
    fn properties(&mut self) {
        let doc = self.doc;
        self.unexpected(&doc.other, "");
        self.unexpected(&doc.asset.other, "/asset");
        let version = &doc.asset.version;
        let number = |text: &str| {
            let (major, minor) = text.split_once('.')?;
            Some((major.parse::<u32>().ok()?, minor.parse::<u32>().ok()?))
        };
        match number(version) {
            None if version.is_empty() => {
                self.add("UNDEFINED_PROPERTY", "/asset", "'version' must be defined")
            }
            None => self.add(
                "PATTERN_MISMATCH",
                "/asset/version",
                format!("'{version}' is not a version number"),
            ),
            Some((2, 0)) => {}
            Some((2, minor)) => self.add(
                "UNKNOWN_ASSET_MINOR_VERSION",
                "/asset/version",
                format!("unknown glTF minor version {minor}"),
            ),
            Some((major, _)) => self.add(
                "UNKNOWN_ASSET_MAJOR_VERSION",
                "/asset/version",
                format!("unknown glTF major version {major}"),
            ),
        }
        if let Some(min) = &doc.asset.min_version {
            if number(min).is_none() {
                self.add(
                    "PATTERN_MISMATCH",
                    "/asset/minVersion",
                    format!("'{min}' is not a version number"),
                );
            } else if number(min) > number(version) {
                self.add(
                    "ASSET_MIN_VERSION_GREATER_THAN_VERSION",
                    "/asset/minVersion",
                    format!("minVersion {min} is greater than version {version}"),
                );
            }
        }
        for (i, scene) in doc.scenes.iter().enumerate() {
            let at = format!("/scenes/{i}");
            self.unexpected(&scene.other, &at);
            self.unique(&scene.nodes, &format!("{at}/nodes"));
        }
        for (i, node) in doc.nodes.iter().enumerate() {
            let at = format!("/nodes/{i}");
            self.unexpected(&node.other, &at);
            self.unique(&node.children, &format!("{at}/children"));
            if let Some(rotation) = node.rotation {
                for (c, value) in rotation.into_iter().enumerate() {
                    self.range(Some(value), -1.0, 1.0, format!("{at}/rotation/{c}"));
                }
                let length = rotation.iter().map(|v| v * v).sum::<f64>().sqrt();
                if (length - 1.0).abs() > f64::from(UNIT_VEC4) {
                    self.add(
                        "ROTATION_NON_UNIT",
                        format!("{at}/rotation"),
                        format!("the rotation quaternion has length {length:.5}"),
                    );
                }
            }
            if let Some(matrix) = node.matrix {
                if node.translation.is_some() || node.rotation.is_some() || node.scale.is_some() {
                    self.add(
                        "NODE_MATRIX_TRS",
                        format!("{at}/matrix"),
                        "a node has either a matrix or translation, rotation and scale",
                    );
                }
                let identity: [f64; 16] = std::array::from_fn(|i| f64::from(u8::from(i % 5 == 0)));
                if matrix == identity {
                    self.add(
                        "NODE_MATRIX_DEFAULT",
                        format!("{at}/matrix"),
                        "the matrix is the identity",
                    );
                } else if !is_trs(&matrix) {
                    self.add(
                        "NODE_MATRIX_NON_TRS",
                        format!("{at}/matrix"),
                        "the matrix is not a translation, rotation and scale",
                    );
                }
            }
        }
        for (i, mesh) in doc.meshes.iter().enumerate() {
            let at = format!("/meshes/{i}");
            self.unexpected(&mesh.other, &at);
            self.empty(mesh.primitives.is_empty(), format!("{at}/primitives"));
            for (p, primitive) in mesh.primitives.iter().enumerate() {
                let at = format!("{at}/primitives/{p}");
                self.unexpected(&primitive.other, &at);
                self.empty(primitive.attributes.is_empty(), format!("{at}/attributes"));
                for (t, target) in primitive.targets.iter().enumerate() {
                    self.empty(target.is_empty(), format!("{at}/targets/{t}"));
                }
                self.range(
                    primitive.mode.map(f64::from),
                    0.0,
                    6.0,
                    format!("{at}/mode"),
                );
            }
        }
        for (i, material) in doc.materials.iter().enumerate() {
            self.material(material, &format!("/materials/{i}"));
        }
        for (i, texture) in doc.textures.iter().enumerate() {
            self.unexpected(&texture.other, &format!("/textures/{i}"));
        }
        for (i, sampler) in doc.samplers.iter().enumerate() {
            let at = format!("/samplers/{i}");
            self.unexpected(&sampler.other, &at);
            self.listed(sampler.mag_filter, &[9728, 9729], format!("{at}/magFilter"));
            self.listed(
                sampler.min_filter,
                &[9728, 9729, 9984, 9985, 9986, 9987],
                format!("{at}/minFilter"),
            );
            for (name, wrap) in [("wrapS", sampler.wrap_s), ("wrapT", sampler.wrap_t)] {
                self.listed(wrap, &[33071, 33648, 10497], format!("{at}/{name}"));
            }
        }
        for (i, camera) in doc.cameras.iter().enumerate() {
            self.camera(camera, &format!("/cameras/{i}"));
        }
        for (i, skin) in doc.skins.iter().enumerate() {
            let at = format!("/skins/{i}");
            self.unexpected(&skin.other, &at);
            self.empty(skin.joints.is_empty(), format!("{at}/joints"));
            self.unique(&skin.joints, &format!("{at}/joints"));
        }
        for (i, animation) in doc.animations.iter().enumerate() {
            let at = format!("/animations/{i}");
            self.unexpected(&animation.other, &at);
            self.empty(animation.channels.is_empty(), format!("{at}/channels"));
            self.empty(animation.samplers.is_empty(), format!("{at}/samplers"));
        }
    }

    fn material(&mut self, material: &Material, at: &str) {
        self.unexpected(&material.other, at);
        if let Some(pbr) = &material.pbr_metallic_roughness {
            let at = format!("{at}/pbrMetallicRoughness");
            self.unexpected(&pbr.other, &at);
            self.range(
                pbr.metallic_factor,
                0.0,
                1.0,
                format!("{at}/metallicFactor"),
            );
            self.range(
                pbr.roughness_factor,
                0.0,
                1.0,
                format!("{at}/roughnessFactor"),
            );
            for (c, value) in pbr.base_color_factor.iter().flatten().enumerate() {
                self.range(Some(*value), 0.0, 1.0, format!("{at}/baseColorFactor/{c}"));
            }
        }
        for (c, value) in material.emissive_factor.iter().flatten().enumerate() {
            self.range(Some(*value), 0.0, 1.0, format!("{at}/emissiveFactor/{c}"));
        }
        if let Some(info) = &material.occlusion_texture {
            self.range(
                info.strength,
                0.0,
                1.0,
                format!("{at}/occlusionTexture/strength"),
            );
        }
        self.range(
            material.alpha_cutoff,
            0.0,
            f64::MAX,
            format!("{at}/alphaCutoff"),
        );
        let mode = material.alpha_mode.as_deref();
        if mode.is_some_and(|mode| !["OPAQUE", "MASK", "BLEND"].contains(&mode)) {
            self.add(
                "VALUE_NOT_IN_LIST",
                format!("{at}/alphaMode"),
                format!(
                    "'{}' is not OPAQUE, MASK or BLEND",
                    mode.unwrap_or_default()
                ),
            );
        }
        if material.alpha_cutoff.is_some() && mode != Some("MASK") {
            self.add(
                "MATERIAL_ALPHA_CUTOFF_INVALID_MODE",
                format!("{at}/alphaCutoff"),
                "alphaCutoff only applies to the MASK alpha mode",
            );
        }
    }

    fn camera(&mut self, camera: &Camera, at: &str) {
        self.unexpected(&camera.other, at);
        if camera.kind.is_empty() {
            self.add("UNDEFINED_PROPERTY", at, "'type' must be defined");
        }
        if camera.perspective.is_some() == camera.orthographic.is_some() {
            self.add(
                "ONE_OF_MISMATCH",
                at,
                "exactly one of perspective and orthographic must be defined",
            );
        }
        let (projection, znear, zfar) = match (&camera.perspective, &camera.orthographic) {
            (Some(p), _) => {
                self.range(
                    Some(p.yfov),
                    f64::MIN_POSITIVE,
                    f64::MAX,
                    format!("{at}/perspective/yfov"),
                );
                self.range(
                    Some(p.znear),
                    f64::MIN_POSITIVE,
                    f64::MAX,
                    format!("{at}/perspective/znear"),
                );
                self.range(
                    p.aspect_ratio,
                    f64::MIN_POSITIVE,
                    f64::MAX,
                    format!("{at}/perspective/aspectRatio"),
                );
                if p.yfov >= std::f64::consts::PI {
                    self.add(
                        "CAMERA_YFOV_GEQUAL_PI",
                        format!("{at}/perspective/yfov"),
                        "yfov should be less than pi",
                    );
                }
                ("perspective", p.znear, p.zfar)
            }
            (None, Some(o)) => {
                if o.xmag == 0.0 || o.ymag == 0.0 {
                    self.add(
                        "CAMERA_XMAG_YMAG_ZERO",
                        format!("{at}/orthographic"),
                        "xmag and ymag must not be zero",
                    );
                } else if o.xmag < 0.0 || o.ymag < 0.0 {
                    self.add(
                        "CAMERA_XMAG_YMAG_NEGATIVE",
                        format!("{at}/orthographic"),
                        "xmag and ymag should not be negative",
                    );
                }
                self.range(
                    Some(o.znear),
                    0.0,
                    f64::MAX,
                    format!("{at}/orthographic/znear"),
                );
                ("orthographic", o.znear, Some(o.zfar))
            }
            (None, None) => return,
        };
        if zfar.is_some_and(|zfar| zfar <= znear) {
            self.add(
                "CAMERA_ZFAR_LEQUAL_ZNEAR",
                format!("{at}/{projection}"),
                "zfar must be greater than znear",
            );
        }
    }

    fn extensions(&mut self) {
        let doc = self.doc;
        let used: BTreeSet<&str> = doc.extensions_used.iter().map(String::as_str).collect();
        for (i, name) in doc.extensions_required.iter().enumerate() {
            if !used.contains(name.as_str()) {
                self.add(
                    "UNSATISFIED_DEPENDENCY",
                    format!("/extensionsRequired/{i}"),
                    format!("{name} is required but not listed in extensionsUsed"),
                );
            }
        }
        let mut seen = BTreeSet::new();
        for (i, name) in doc.extensions_used.iter().enumerate() {
            if !seen.insert(name) {
                self.add(
                    "DUPLICATE_ELEMENTS",
                    format!("/extensionsUsed/{i}"),
                    "duplicate element",
                );
            }
            if !KNOWN_EXTENSIONS.contains(&name.as_str()) {
                self.add(
                    "UNSUPPORTED_EXTENSION",
                    format!("/extensionsUsed/{i}"),
                    format!("the content of {name} is not validated"),
                );
            }
        }
        let mut undeclared = Vec::new();
        doc.clone().visit_extensions(&mut |extensions, pointer| {
            for (name, payload) in extensions {
                let at = format!("{pointer}/extensions/{name}");
                if KNOWN_EXTENSIONS.contains(&name.as_str()) {
                    extension_references(name, payload, &at, &mut self.report);
                }
                if !used.contains(name.as_str()) {
                    undeclared.push((at, name.clone()));
                }
            }
        });
        for (pointer, name) in undeclared {
            self.add(
                "UNDECLARED_EXTENSION",
                pointer,
                format!("{name} is not declared in extensionsUsed"),
            );
        }
        // Without this one the file cannot be read at all.
        let name = "KHR_mesh_quantization";
        if used.contains(name) && !doc.extensions_required.iter().any(|r| r == name) {
            self.add(
                "NON_REQUIRED_EXTENSION",
                "/extensionsRequired",
                format!("{name} cannot be optional"),
            );
        }
    }

    fn references(&mut self) {
        let mut broken = Vec::new();
        let mut used: BTreeMap<Kind, BTreeSet<u32>> = BTreeMap::new();
        let doc = self.doc;
        // The visitor needs `&mut`; nothing is written.
        doc.clone().visit_refs(&mut |kind, index, pointer| {
            if *index as usize >= doc.count(kind) {
                broken.push((pointer.to_owned(), kind, *index));
            } else {
                used.entry(kind).or_default().insert(*index);
            }
        });
        for (pointer, kind, index) in broken {
            self.add(
                "UNRESOLVED_REFERENCE",
                pointer,
                format!("there is no {}[{index}]", kind.array()),
            );
        }
        for (a, animation) in doc.animations.iter().enumerate() {
            for (c, channel) in animation.channels.iter().enumerate() {
                if channel.sampler as usize >= animation.samplers.len() {
                    self.add(
                        "UNRESOLVED_REFERENCE",
                        format!("/animations/{a}/channels/{c}/sampler"),
                        format!("there is no samplers[{}]", channel.sampler),
                    );
                }
            }
        }
        // Unknown extensions may use objects in ways this crate cannot see.
        if !doc.unknown_index_extensions().is_empty() {
            return;
        }
        for kind in Kind::CORE {
            if matches!(kind, Kind::Scene | Kind::Animation) {
                continue;
            }
            // Nodes only count as unused when there are scenes to use them.
            if kind == Kind::Node && doc.scenes.is_empty() {
                continue;
            }
            let used = used.get(&kind);
            for index in 0..doc.count(kind) as u32 {
                if used.is_none_or(|used| !used.contains(&index)) {
                    self.add(
                        "UNUSED_OBJECT",
                        format!("/{}/{index}", kind.array()),
                        "nothing uses this object",
                    );
                }
            }
        }
    }

    fn buffers(&mut self) {
        let doc = self.doc;
        for (i, buffer) in doc.buffers.iter().enumerate() {
            let at = format!("/buffers/{i}");
            self.unexpected(&buffer.other, &at);
            if buffer.byte_length == 0 {
                self.add(
                    "VALUE_NOT_IN_RANGE",
                    format!("{at}/byteLength"),
                    "0 is out of range",
                );
            }
            if let Some(uri) = &buffer.uri {
                self.uri(uri, &format!("{at}/uri"));
                let mime = uri
                    .strip_prefix("data:")
                    .and_then(|rest| rest.split([';', ',']).next());
                if let Some(mime) = mime {
                    if !["application/octet-stream", "application/gltf-buffer"].contains(&mime) {
                        self.add(
                            "BUFFER_DATA_URI_MIME_TYPE_INVALID",
                            format!("{at}/uri"),
                            format!("'{mime}' is not a media type for buffers"),
                        );
                    }
                }
            }
        }
        for (i, view) in doc.buffer_views.iter().enumerate() {
            let at = format!("/bufferViews/{i}");
            self.unexpected(&view.other, &at);
            self.listed(
                view.target,
                &[ARRAY_BUFFER, ELEMENT_ARRAY_BUFFER],
                format!("{at}/target"),
            );
            if view.byte_length == 0 {
                self.add(
                    "VALUE_NOT_IN_RANGE",
                    format!("{at}/byteLength"),
                    "0 is out of range",
                );
            }
            if let Some(stride) = view.byte_stride {
                self.range(Some(stride as f64), 4.0, 252.0, format!("{at}/byteStride"));
                if !stride.is_multiple_of(4) {
                    self.add(
                        "VALUE_MULTIPLE_OF",
                        format!("{at}/byteStride"),
                        format!("{stride} is not a multiple of 4"),
                    );
                }
                if view.target == Some(ELEMENT_ARRAY_BUFFER) {
                    self.add(
                        "BUFFER_VIEW_INVALID_BYTE_STRIDE",
                        format!("{at}/byteStride"),
                        "only vertex data can have a byteStride",
                    );
                }
                if stride > view.byte_length {
                    self.add(
                        "BUFFER_VIEW_TOO_BIG_BYTE_STRIDE",
                        format!("{at}/byteStride"),
                        format!(
                            "byteStride {stride} is greater than byteLength {}",
                            view.byte_length
                        ),
                    );
                }
            }
            let end = view
                .byte_offset
                .unwrap_or(0)
                .saturating_add(view.byte_length);
            let buffer = &doc[view.buffer];
            if end > buffer.byte_length {
                self.add(
                    "BUFFER_VIEW_TOO_LONG",
                    at.clone(),
                    format!(
                        "ends at byte {end} of buffer {} with {} bytes",
                        view.buffer.raw(),
                        buffer.byte_length
                    ),
                );
            }
            for name in MESHOPT_EXTENSIONS {
                let Some(payload) = view.extensions.get(name) else {
                    continue;
                };
                let field = |key: &str| payload.get(key).and_then(Value::as_u64);
                let fits = field("buffer")
                    .and_then(|buffer| doc.buffers.get(buffer as usize))
                    .zip(field("byteLength"))
                    .is_some_and(|(buffer, length)| {
                        field("byteOffset").unwrap_or(0).saturating_add(length)
                            <= buffer.byte_length
                    });
                if !fits {
                    self.add(
                        "BUFFER_VIEW_TOO_LONG",
                        format!("{at}/extensions/{name}"),
                        "the compressed range does not fit its buffer",
                    );
                }
            }
        }
    }

    fn uri(&mut self, uri: &str, pointer: &str) {
        let absolute = uri.starts_with('/')
            || uri
                .split(['/', '?', '#'])
                .next()
                .is_some_and(|first| first.contains(':'));
        if absolute && !uri.starts_with("data:") {
            self.add(
                "NON_RELATIVE_URI",
                pointer,
                format!("'{uri}' is not a relative URI"),
            );
        }
    }

    fn accessors(&mut self) {
        let doc = self.doc;
        let draco = doc
            .meshes
            .iter()
            .flat_map(|mesh| &mesh.primitives)
            .any(|p| p.extensions.contains_key("KHR_draco_mesh_compression"));
        for (i, accessor) in doc.accessors.iter().enumerate() {
            let at = format!("/accessors/{i}");
            self.unexpected(&accessor.other, &at);
            if accessor.count == 0 {
                self.add(
                    "VALUE_NOT_IN_RANGE",
                    format!("{at}/count"),
                    "0 is out of range",
                );
            }
            let (Some(component), Some(element)) = (accessor.component(), accessor.element())
            else {
                if accessor.component().is_none() {
                    self.add(
                        "VALUE_NOT_IN_LIST",
                        format!("{at}/componentType"),
                        format!("{} is not a component type", accessor.component_type),
                    );
                }
                if accessor.element().is_none() {
                    self.add(
                        "VALUE_NOT_IN_LIST",
                        format!("{at}/type"),
                        format!("'{}' is not an accessor type", accessor.kind),
                    );
                }
                continue;
            };
            if accessor.is_normalized() && matches!(component, Component::U32 | Component::F32) {
                self.add(
                    "ACCESSOR_NORMALIZED_INVALID",
                    format!("{at}/normalized"),
                    format!("{} accessors cannot be normalized", component.name()),
                );
            }
            for (name, bounds) in [("min", &accessor.min), ("max", &accessor.max)] {
                if !bounds.is_empty() && bounds.len() != element.components() {
                    self.add(
                        "ARRAY_LENGTH_NOT_IN_LIST",
                        format!("{at}/{name}"),
                        format!("has {} values for {}", bounds.len(), element.name()),
                    );
                }
            }
            let size = element.size(component) as u64;
            if let Some(view_index) = accessor.buffer_view {
                let view = &doc[view_index];
                let offset = accessor.byte_offset.unwrap_or(0);
                // Only the alignment matters, which wrapping keeps.
                let total = offset.wrapping_add(view.byte_offset.unwrap_or(0));
                if !offset.is_multiple_of(component.size() as u64) {
                    self.add(
                        "ACCESSOR_OFFSET_ALIGNMENT",
                        format!("{at}/byteOffset"),
                        format!("offset {offset} is not a multiple of {}", component.size()),
                    );
                } else if !total.is_multiple_of(component.size() as u64) {
                    self.add(
                        "ACCESSOR_TOTAL_OFFSET_ALIGNMENT",
                        at.clone(),
                        format!(
                            "the total offset {total} is not a multiple of {}",
                            component.size()
                        ),
                    );
                }
                let matrix = matches!(element, Element::Mat2 | Element::Mat3 | Element::Mat4);
                if matrix && !total.is_multiple_of(4) {
                    self.add(
                        "ACCESSOR_MATRIX_ALIGNMENT",
                        format!("{at}/byteOffset"),
                        "matrices must be aligned to 4 bytes",
                    );
                }
                if view.byte_stride.is_some_and(|stride| stride < size) {
                    self.add(
                        "ACCESSOR_SMALL_BYTESTRIDE",
                        at.clone(),
                        format!(
                            "the byteStride {} is less than the element size {size}",
                            view.byte_stride.unwrap_or(0)
                        ),
                    );
                }
                let stride = view.byte_stride.unwrap_or(size);
                let length = accessor
                    .count
                    .saturating_sub(1)
                    .saturating_mul(stride)
                    .saturating_add(size);
                if accessor.count > 0 && offset.saturating_add(length) > view.byte_length {
                    self.add(
                        "ACCESSOR_TOO_LONG",
                        at.clone(),
                        format!(
                            "needs {length} bytes at offset {offset} of buffer view {} with {}",
                            view_index.raw(),
                            view.byte_length
                        ),
                    );
                }
            } else if accessor.byte_offset.is_some() && !draco {
                self.add(
                    "UNSATISFIED_DEPENDENCY",
                    format!("{at}/byteOffset"),
                    "byteOffset needs a bufferView",
                );
            }
            if let Some(sparse) = &accessor.sparse {
                let at = format!("{at}/sparse");
                if sparse.count > accessor.count {
                    self.add(
                        "ACCESSOR_SPARSE_COUNT_OUT_OF_RANGE",
                        format!("{at}/count"),
                        format!("replaces {} of {} elements", sparse.count, accessor.count),
                    );
                }
                self.listed(
                    Some(sparse.indices.component_type),
                    &[5121, 5123, 5125],
                    format!("{at}/indices/componentType"),
                );
                let index_size = Component::from_gl(sparse.indices.component_type)
                    .map_or(4, |component| component.size() as u64);
                for (name, view, offset, size) in [
                    (
                        "indices",
                        sparse.indices.buffer_view,
                        sparse.indices.byte_offset,
                        index_size,
                    ),
                    (
                        "values",
                        sparse.values.buffer_view,
                        sparse.values.byte_offset,
                        size,
                    ),
                ] {
                    let offset = offset.unwrap_or(0);
                    let length = sparse.count.saturating_mul(size);
                    if offset.saturating_add(length) > doc[view].byte_length {
                        self.add(
                            "ACCESSOR_TOO_LONG",
                            format!("{at}/{name}"),
                            format!("needs {length} bytes at offset {offset}"),
                        );
                    }
                }
            }
        }
    }

    /// Records how an accessor is used and reports conflicting uses.
    fn note(&mut self, accessor: Index<Accessor>, usage: Usage, pointer: &str) {
        match self.usage.get(&accessor.get()) {
            Some(known) if *known != usage => {
                let known = known.name();
                self.add(
                    "ACCESSOR_USAGE_OVERRIDE",
                    pointer,
                    format!("used as {known} before and as {} here", usage.name()),
                );
            }
            Some(_) => {}
            None => {
                self.usage.insert(accessor.get(), usage);
            }
        }
    }

    fn nodes(&mut self) {
        let doc = self.doc;
        for (i, node) in doc.nodes.iter().enumerate() {
            for (c, child) in node.children.iter().enumerate() {
                match self.parents[child.get()] {
                    Some(parent) if parent != i => self.add(
                        "NODE_PARENT_OVERRIDE",
                        format!("/nodes/{i}/children/{c}"),
                        format!("node {} is already a child of node {parent}", child.raw()),
                    ),
                    _ => self.parents[child.get()] = Some(i),
                }
            }
        }
        match Tree::new(&self.parents) {
            Ok(tree) => self.tree = Some(tree),
            Err(node) => self.add("NODE_LOOP", format!("/nodes/{node}"), "is its own ancestor"),
        }
        let mut skin_nodes = BTreeSet::new();
        for skin in &doc.skins {
            skin_nodes.extend(skin.skeleton.iter().chain(&skin.joints).copied());
        }
        let apart = self.skins_apart();
        for (s, scene) in doc.scenes.iter().enumerate() {
            for (n, node) in scene.nodes.iter().enumerate() {
                if self.parents[node.get()].is_some() {
                    self.add(
                        "SCENE_NON_ROOT_NODE",
                        format!("/scenes/{s}/nodes/{n}"),
                        format!("node {} is not a root node", node.raw()),
                    );
                }
            }
        }
        for (i, node) in doc.nodes.iter().enumerate() {
            let at = format!("/nodes/{i}");
            let Some(mesh_index) = node.mesh else {
                if node.skin.is_some() {
                    self.add(
                        "UNSATISFIED_DEPENDENCY",
                        format!("{at}/skin"),
                        "needs a mesh",
                    );
                }
                let is_target = skin_nodes.contains(&Index::new(i as u32));
                let blank = node.children.is_empty()
                    && node.camera.is_none()
                    && node.extensions.is_empty()
                    && !is_target;
                if blank {
                    self.add("NODE_EMPTY", at, "the node has no content");
                }
                continue;
            };
            let mesh = &doc[mesh_index];
            let targets = mesh.primitives.first().map_or(0, |p| p.targets.len());
            if !node.weights.is_empty() && node.weights.len() != targets {
                self.add(
                    "NODE_WEIGHTS_INVALID",
                    format!("{at}/weights"),
                    format!("{} weights for {targets} morph targets", node.weights.len()),
                );
            }
            let skinned = mesh
                .primitives
                .iter()
                .any(|p| p.attributes.contains_key("JOINTS_0"));
            if let Some(skin) = node.skin {
                if !skinned {
                    self.add(
                        "NODE_SKIN_WITH_NON_SKINNED_MESH",
                        at.clone(),
                        "the node has a skin but its mesh has no joints",
                    );
                }
                if self.parents[i].is_some() {
                    self.add(
                        "NODE_SKINNED_MESH_NON_ROOT",
                        at.clone(),
                        "the transform of the parents does not affect a skinned mesh",
                    );
                }
                let moved = node.matrix.is_some()
                    || node.translation.is_some_and(|t| t != [0.0; 3])
                    || node.rotation.is_some_and(|r| r != [0.0, 0.0, 0.0, 1.0])
                    || node.scale.is_some_and(|s| s != [1.0; 3]);
                if moved {
                    self.add(
                        "NODE_SKINNED_MESH_LOCAL_TRANSFORMS",
                        at.clone(),
                        "the transform of the node does not affect a skinned mesh",
                    );
                }
                let root = self.tree.as_ref().map(|tree| tree.root[i]);
                if root.is_some_and(|root| apart.contains(&(root, skin))) {
                    self.add(
                        "NODE_SKIN_NO_SCENE",
                        at,
                        "a scene shows the skinned mesh but not its joints",
                    );
                }
            } else if skinned {
                self.add(
                    "NODE_SKINNED_MESH_WITHOUT_SKIN",
                    at,
                    "the mesh has joints but the node has no skin",
                );
            }
        }
    }

    /// Joints must be in every scene that shows the mesh they deform: the
    /// pairs of a root node and a skin for which a scene has only the former.
    fn skins_apart(&self) -> BTreeSet<(usize, Index<Skin>)> {
        let mut apart = BTreeSet::new();
        let Some(tree) = &self.tree else {
            return apart;
        };
        let mut pairs: BTreeSet<(Index<Skin>, usize)> = BTreeSet::new();
        for (i, node) in self.doc.nodes.iter().enumerate() {
            if let (Some(_), Some(skin)) = (node.mesh, node.skin) {
                pairs.insert((skin, tree.root[i]));
            }
        }
        let mut shown = vec![BTreeSet::new(); self.doc.nodes.len()];
        for (i, scene) in self.doc.scenes.iter().enumerate() {
            for node in &scene.nodes {
                shown[node.get()].insert(i);
            }
        }
        // Many skins and nodes may share the same few roots.
        let mut known: HashMap<(BTreeSet<usize>, usize), bool> = HashMap::new();
        for (skin, root) in pairs {
            let joints = self.doc[skin].joints.iter();
            let roots: BTreeSet<usize> = joints.map(|joint| tree.root[joint.get()]).collect();
            let fault = known.entry((roots, root)).or_insert_with_key(|(roots, _)| {
                let mut joints = roots.iter().filter(|joint| **joint != root);
                !joints.all(|joint| shown[root].is_subset(&shown[*joint]))
            });
            if *fault {
                apart.insert((root, skin));
            }
        }
        apart
    }

    fn meshes(&mut self) {
        let doc = self.doc;
        let mut view_use: HashMap<usize, u32> = HashMap::new();
        let mut view_attributes: HashMap<usize, BTreeSet<usize>> = HashMap::new();
        let mut missing_target = BTreeMap::new();
        for (m, mesh) in doc.meshes.iter().enumerate() {
            let at = format!("/meshes/{m}");
            let target_counts: BTreeSet<usize> =
                mesh.primitives.iter().map(|p| p.targets.len()).collect();
            if target_counts.len() > 1 {
                self.add(
                    "MESH_PRIMITIVES_UNEQUAL_TARGETS_COUNT",
                    format!("{at}/primitives"),
                    "all primitives must have the same number of morph targets",
                );
            }
            if let Some(count) = target_counts.first() {
                if !mesh.weights.is_empty() && mesh.weights.len() != *count {
                    self.add(
                        "MESH_INVALID_WEIGHTS_COUNT",
                        format!("{at}/weights"),
                        format!("{} weights for {count} morph targets", mesh.weights.len()),
                    );
                }
            }
            for (p, primitive) in mesh.primitives.iter().enumerate() {
                let at = format!("{at}/primitives/{p}");
                let compressed = primitive
                    .extensions
                    .contains_key("KHR_draco_mesh_compression");
                self.primitive(primitive, &at);
                let mut views = Vec::new();
                for (name, accessor) in &primitive.attributes {
                    views.push((format!("attributes/{name}"), *accessor, ARRAY_BUFFER));
                }
                for (t, target) in primitive.targets.iter().enumerate() {
                    for (name, accessor) in target {
                        views.push((format!("targets/{t}/{name}"), *accessor, ARRAY_BUFFER));
                    }
                }
                if let Some(indices) = primitive.indices {
                    views.push(("indices".to_owned(), indices, ELEMENT_ARRAY_BUFFER));
                }
                for (name, accessor, wanted) in views {
                    let pointer = format!("{at}/{name}");
                    let Some(view_index) = doc[accessor].buffer_view else {
                        continue;
                    };
                    if compressed {
                        continue;
                    }
                    let view = &doc[view_index];
                    let known = *view_use.entry(view_index.get()).or_insert_with(|| {
                        let declared = view
                            .target
                            .filter(|target| [ARRAY_BUFFER, ELEMENT_ARRAY_BUFFER].contains(target));
                        declared.unwrap_or(wanted)
                    });
                    if known != wanted {
                        self.add(
                            "BUFFER_VIEW_TARGET_OVERRIDE",
                            pointer.clone(),
                            format!("buffer view {} is also used as {known}", view_index.raw()),
                        );
                    }
                    if view.target.is_none() {
                        missing_target
                            .entry(view_index.get())
                            .or_insert(pointer.clone());
                    }
                    if wanted == ARRAY_BUFFER {
                        let users = view_attributes.entry(view_index.get()).or_default();
                        let fresh = users.insert(accessor.get());
                        if fresh && users.len() == 2 && view.byte_stride.is_none() {
                            self.add(
                                "MESH_PRIMITIVE_ACCESSOR_WITHOUT_BYTESTRIDE",
                                pointer,
                                "accessors that share a buffer view need a byteStride",
                            );
                        }
                    }
                }
            }
        }
        for (i, image) in doc.images.iter().enumerate() {
            let known = image.buffer_view.map(|view| view_use.get(&view.get()));
            if let Some(Some(known)) = known {
                self.add(
                    "BUFFER_VIEW_TARGET_OVERRIDE",
                    format!("/images/{i}/bufferView"),
                    format!("the buffer view is also used as {known}"),
                );
            }
        }
        for (view, pointer) in missing_target {
            self.add(
                "BUFFER_VIEW_TARGET_MISSING",
                pointer,
                format!("buffer view {view} should have a target"),
            );
        }
    }

    fn primitive(&mut self, primitive: &Primitive, at: &str) {
        let doc = self.doc;
        let vertices = primitive.attributes.first().map(|(_, a)| doc[*a].count);
        let mut sets: BTreeMap<&str, BTreeSet<u32>> = BTreeMap::new();
        for (name, index) in &primitive.attributes {
            let pointer = format!("{at}/attributes/{name}");
            self.note(*index, Usage::Attribute, &pointer);
            let accessor = &doc[*index];
            if name.starts_with('_') {
                // Application-specific semantics have any format but 32-bit integers.
                if accessor.component() == Some(Component::U32) {
                    self.add(
                        "MESH_PRIMITIVE_ATTRIBUTES_ACCESSOR_UNSIGNED_INT",
                        pointer.clone(),
                        "vertex attributes cannot be UNSIGNED_INT",
                    );
                }
            } else {
                let base = match name.rsplit_once('_') {
                    Some((base @ ("TEXCOORD" | "COLOR" | "JOINTS" | "WEIGHTS"), set)) => {
                        match set.parse() {
                            Ok(number) if set == "0" || !set.starts_with('0') => {
                                sets.entry(base).or_default().insert(number);
                                Some(base)
                            }
                            _ => None,
                        }
                    }
                    _ => ["POSITION", "NORMAL", "TANGENT"]
                        .into_iter()
                        .find(|known| known == name),
                };
                match base {
                    None => self.add(
                        "MESH_PRIMITIVE_INVALID_ATTRIBUTE",
                        pointer.clone(),
                        format!("'{name}' is not an attribute name"),
                    ),
                    Some(base) => self.attribute_format(base, accessor, false, &pointer),
                }
            }
            if Some(accessor.count) != vertices {
                self.add(
                    "MESH_PRIMITIVE_UNEQUAL_ACCESSOR_COUNT",
                    pointer.clone(),
                    format!(
                        "{} elements instead of {}",
                        accessor.count,
                        vertices.unwrap_or(0)
                    ),
                );
            }
            self.alignment(accessor, &pointer);
            if name == "POSITION" && (accessor.min.is_empty() || accessor.max.is_empty()) {
                self.add(
                    "MESH_PRIMITIVE_POSITION_ACCESSOR_WITHOUT_BOUNDS",
                    pointer,
                    "min and max must be defined for POSITION",
                );
            }
        }
        for (base, numbers) in &sets {
            let count = numbers.len() as u32;
            if numbers.last().is_some_and(|last| *last != count - 1) {
                self.add(
                    "MESH_PRIMITIVE_INDEXED_SEMANTIC_CONTINUITY",
                    format!("{at}/attributes"),
                    format!("{base}_n must start at 0 without gaps"),
                );
            }
        }
        let count = |base: &str| sets.get(base).map_or(0, BTreeSet::len);
        if count("JOINTS") != count("WEIGHTS") {
            self.add(
                "MESH_PRIMITIVE_JOINTS_WEIGHTS_MISMATCH",
                format!("{at}/attributes"),
                format!(
                    "{} JOINTS and {} WEIGHTS sets",
                    count("JOINTS"),
                    count("WEIGHTS")
                ),
            );
        }
        let has = |name: &str| primitive.attributes.contains_key(name);
        if !primitive.attributes.is_empty() && !has("POSITION") {
            self.add(
                "MESH_PRIMITIVE_NO_POSITION",
                format!("{at}/attributes"),
                "there is no POSITION attribute",
            );
        }
        if has("TANGENT") && !has("NORMAL") {
            self.add(
                "MESH_PRIMITIVE_TANGENT_WITHOUT_NORMAL",
                format!("{at}/attributes"),
                "TANGENT needs NORMAL",
            );
        }
        let mut drawn = vertices;
        if let Some(index) = primitive.indices {
            let pointer = format!("{at}/indices");
            self.note(index, Usage::Indices, &pointer);
            let accessor = &doc[index];
            drawn = Some(accessor.count);
            let good = accessor.element() == Some(Element::Scalar)
                && !accessor.is_normalized()
                && matches!(
                    accessor.component(),
                    Some(Component::U8 | Component::U16 | Component::U32)
                );
            if !good {
                self.add(
                    "MESH_PRIMITIVE_INDICES_ACCESSOR_INVALID_FORMAT",
                    pointer.clone(),
                    format!("{} is not an index format", describe(accessor)),
                );
            }
            if accessor
                .buffer_view
                .is_some_and(|view| doc[view].byte_stride.is_some())
            {
                self.add(
                    "MESH_PRIMITIVE_INDICES_ACCESSOR_WITH_BYTESTRIDE",
                    pointer,
                    "indices cannot have a byteStride",
                );
            }
        }
        if let (Some(drawn), Some(topology)) = (drawn, primitive.topology()) {
            let fits = match topology {
                Topology::Points => true,
                Topology::Lines => drawn.is_multiple_of(2),
                Topology::LineLoop | Topology::LineStrip => drawn >= 2,
                Topology::Triangles => drawn.is_multiple_of(3),
                Topology::TriangleStrip | Topology::TriangleFan => drawn >= 3,
            };
            if !fits {
                self.add(
                    "MESH_PRIMITIVE_INCOMPATIBLE_MODE",
                    at,
                    format!("{drawn} vertices or indices do not fit {topology:?}"),
                );
            }
        }
        for (t, target) in primitive.targets.iter().enumerate() {
            for (name, index) in target {
                let pointer = format!("{at}/targets/{t}/{name}");
                self.note(*index, Usage::Attribute, &pointer);
                let accessor = &doc[*index];
                if !name.starts_with('_') {
                    match primitive.attributes.get(name) {
                        None => self.add(
                            "MESH_PRIMITIVE_MORPH_TARGET_NO_BASE_ACCESSOR",
                            pointer.clone(),
                            format!("the primitive has no {name}"),
                        ),
                        Some(base) if doc[*base].count != accessor.count => self.add(
                            "MESH_PRIMITIVE_MORPH_TARGET_INVALID_ATTRIBUTE_COUNT",
                            pointer.clone(),
                            format!(
                                "{} elements instead of {}",
                                accessor.count, doc[*base].count
                            ),
                        ),
                        Some(_) => {}
                    }
                    let base = name.split('_').next().unwrap_or(name);
                    self.attribute_format(base, accessor, true, &pointer);
                }
                self.alignment(accessor, &pointer);
                if name == "POSITION" && (accessor.min.is_empty() || accessor.max.is_empty()) {
                    self.add(
                        "MESH_PRIMITIVE_POSITION_ACCESSOR_WITHOUT_BOUNDS",
                        pointer,
                        "min and max must be defined for POSITION",
                    );
                }
            }
        }
        if let Some(material) = primitive.material {
            self.primitive_material(primitive, &doc[material], count("TEXCOORD") as u32, at);
        }
        let materials = self.used_texcoords(primitive);
        for set in sets.get("TEXCOORD").into_iter().flatten() {
            let used = |material: &usize| self.texcoords[material].contains(set);
            if !materials.iter().any(used) {
                self.add(
                    "UNUSED_OBJECT",
                    format!("{at}/attributes/TEXCOORD_{set}"),
                    "no texture of the material uses these coordinates",
                );
            }
        }
    }

    /// The materials of a primitive, variants included, after noting the
    /// `TEXCOORD_n` sets they read.
    fn used_texcoords(&mut self, primitive: &Primitive) -> Vec<usize> {
        fn info(value: &Value, used: &mut BTreeSet<u32>) {
            let moved = value
                .get("extensions")
                .and_then(|e| e.get("KHR_texture_transform")?.get("texCoord")?.as_u64());
            let set = moved.or_else(|| value.get("texCoord")?.as_u64());
            used.insert(set.unwrap_or(0) as u32);
        }
        fn walk(value: &Value, used: &mut BTreeSet<u32>) {
            let Value::Object(fields) = value else { return };
            for (name, field) in fields {
                if name.ends_with("Texture") {
                    info(field, used);
                } else if name != "extras" {
                    walk(field, used);
                }
            }
        }
        let mappings = primitive
            .extensions
            .get("KHR_materials_variants")
            .and_then(|payload| payload.get("mappings")?.as_array());
        let variants = mappings
            .into_iter()
            .flatten()
            .filter_map(|mapping| mapping.get("material")?.as_u64())
            .map(|index| index as usize);
        let own = primitive.material.map(Index::get);
        let mut materials: Vec<usize> = own.into_iter().chain(variants).collect();
        materials.retain(|index| {
            let Some(material) = self.doc.materials.get(*index) else {
                return false;
            };
            self.texcoords.entry(*index).or_insert_with(|| {
                let mut sets = BTreeSet::new();
                if let Ok(value) = serde_json::to_value(material) {
                    walk(&value, &mut sets);
                }
                sets
            });
            true
        });
        materials
    }

    fn primitive_material(
        &mut self,
        primitive: &Primitive,
        material: &Material,
        sets: u32,
        at: &str,
    ) {
        let pbr = material.pbr_metallic_roughness.as_ref();
        let slots = [
            (
                "pbrMetallicRoughness/baseColorTexture",
                pbr.and_then(|p| p.base_color_texture.as_ref()),
            ),
            (
                "pbrMetallicRoughness/metallicRoughnessTexture",
                pbr.and_then(|p| p.metallic_roughness_texture.as_ref()),
            ),
            ("normalTexture", material.normal_texture.as_ref()),
            ("occlusionTexture", material.occlusion_texture.as_ref()),
            ("emissiveTexture", material.emissive_texture.as_ref()),
        ];
        for (name, info) in slots {
            let Some(info) = info else { continue };
            // KHR_texture_transform may choose another set.
            let set = info
                .extensions
                .get("KHR_texture_transform")
                .and_then(|payload| payload.get("texCoord")?.as_u64())
                .map_or(info.tex_coord.unwrap_or(0), |set| set as u32);
            if set >= sets {
                self.add(
                    "MESH_PRIMITIVE_TOO_FEW_TEXCOORDS",
                    format!("{at}/material"),
                    format!("{name} needs TEXCOORD_{set}"),
                );
            }
        }
        let has = |name: &str| primitive.attributes.contains_key(name);
        let triangles = !matches!(
            primitive.topology(),
            Some(Topology::Points | Topology::Lines | Topology::LineLoop | Topology::LineStrip)
        );
        let clearcoat = material
            .extensions
            .get("KHR_materials_clearcoat")
            .is_some_and(|payload| payload.get("clearcoatNormalTexture").is_some());
        let anisotropy = material.extensions.contains_key("KHR_materials_anisotropy");
        if triangles && material.normal_texture.is_some() && !has("TANGENT") {
            self.add(
                "MESH_PRIMITIVE_GENERATED_TANGENT_SPACE",
                format!("{at}/material"),
                "the normal map needs tangents, which the primitive does not have",
            );
        }
        if has("TANGENT") && material.normal_texture.is_none() && !clearcoat && !anisotropy {
            self.add(
                "UNUSED_MESH_TANGENT",
                format!("{at}/attributes/TANGENT"),
                "the material has no normal map",
            );
        }
    }

    fn alignment(&mut self, accessor: &Accessor, pointer: &str) {
        let Some(view) = accessor.buffer_view else {
            return;
        };
        let view = &self.doc[view];
        let offset = accessor.byte_offset.unwrap_or(0);
        let offset = offset.wrapping_add(view.byte_offset.unwrap_or(0));
        let size = match (accessor.component(), accessor.element()) {
            (Some(component), Some(element)) => element.size(component) as u64,
            _ => return,
        };
        let stride = view.byte_stride.unwrap_or(size);
        if !offset.is_multiple_of(4) || !stride.is_multiple_of(4) {
            self.add(
                "MESH_PRIMITIVE_ACCESSOR_UNALIGNED",
                pointer,
                "vertex data must be aligned to 4 bytes",
            );
        }
    }

    fn attribute_format(&mut self, base: &str, accessor: &Accessor, morph: bool, pointer: &str) {
        use Component::{F32, I16, I8, U16, U8};
        let (Some(component), Some(element)) = (accessor.component(), accessor.element()) else {
            return;
        };
        let normalized = accessor.is_normalized();
        let unorm = normalized && matches!(component, U8 | U16);
        let snorm = normalized && matches!(component, I8 | I16);
        let small = matches!(component, U8 | U16 | I8 | I16);
        let quantized = self.quantized;
        let (shape, format) = match base {
            "POSITION" => (
                element == Element::Vec3,
                component == F32 || quantized && small && (!morph || matches!(component, I8 | I16)),
            ),
            "NORMAL" => (
                element == Element::Vec3,
                component == F32 || quantized && snorm,
            ),
            "TANGENT" => (
                element == if morph { Element::Vec3 } else { Element::Vec4 },
                component == F32 || quantized && snorm,
            ),
            "TEXCOORD" => (
                element == Element::Vec2,
                component == F32 || unorm || morph && snorm || quantized && small,
            ),
            "COLOR" => (
                matches!(element, Element::Vec3 | Element::Vec4),
                component == F32 || unorm || morph && snorm,
            ),
            "JOINTS" => (
                element == Element::Vec4,
                matches!(component, U8 | U16) && !normalized,
            ),
            "WEIGHTS" => (element == Element::Vec4, component == F32 || unorm),
            _ => (true, true),
        };
        if !(shape && format) {
            self.add(
                "MESH_PRIMITIVE_ATTRIBUTES_ACCESSOR_INVALID_FORMAT",
                pointer,
                format!("{} is not a format for {base}", describe(accessor)),
            );
        }
    }

    fn skins(&mut self) {
        let doc = self.doc;
        for (i, skin) in doc.skins.iter().enumerate() {
            let at = format!("/skins/{i}");
            if let Some(index) = skin.inverse_bind_matrices {
                let pointer = format!("{at}/inverseBindMatrices");
                self.note(index, Usage::InverseBind, &pointer);
                let accessor = &doc[index];
                if accessor.component() != Some(Component::F32)
                    || accessor.element() != Some(Element::Mat4)
                {
                    self.add(
                        "SKIN_IBM_INVALID_FORMAT",
                        pointer.clone(),
                        format!("{} instead of MAT4 FLOAT", describe(accessor)),
                    );
                }
                if (accessor.count as usize) < skin.joints.len() {
                    self.add(
                        "INVALID_IBM_ACCESSOR_COUNT",
                        pointer.clone(),
                        format!(
                            "{} matrices for {} joints",
                            accessor.count,
                            skin.joints.len()
                        ),
                    );
                }
                if accessor
                    .buffer_view
                    .is_some_and(|view| doc[view].byte_stride.is_some())
                {
                    self.add(
                        "SKIN_IBM_ACCESSOR_WITH_BYTESTRIDE",
                        pointer,
                        "inverse bind matrices cannot have a byteStride",
                    );
                }
            }
            let Some(tree) = &self.tree else { continue };
            let mut joints = skin.joints.iter().map(|joint| joint.get());
            let Some(first) = joints.next() else { continue };
            // The nodes of a subtree have consecutive numbers.
            let (mut low, mut high) = (tree.number[first], tree.last[first]);
            let mut together = true;
            for joint in joints {
                together &= tree.root[joint] == tree.root[first];
                low = low.min(tree.number[joint]);
                high = high.max(tree.last[joint]);
            }
            let holds_all = |skeleton: Index<Node>| {
                tree.number[skeleton.get()] <= low && tree.last[skeleton.get()] >= high
            };
            if !together {
                self.add(
                    "SKIN_NO_COMMON_ROOT",
                    format!("{at}/joints"),
                    "the joints have no common root",
                );
            } else if !skin.skeleton.is_none_or(holds_all) {
                self.add(
                    "SKIN_SKELETON_INVALID",
                    format!("{at}/skeleton"),
                    "the skeleton node is not a common root of the joints",
                );
            }
        }
    }

    fn animations(&mut self) {
        let doc = self.doc;
        for (a, animation) in doc.animations.iter().enumerate() {
            let at = format!("/animations/{a}");
            for (s, sampler) in animation.samplers.iter().enumerate() {
                let at = format!("{at}/samplers/{s}");
                self.unexpected(&sampler.other, &at);
                let interpolation = sampler.interpolation.as_deref().unwrap_or("LINEAR");
                if !["LINEAR", "STEP", "CUBICSPLINE"].contains(&interpolation) {
                    self.add(
                        "VALUE_NOT_IN_LIST",
                        format!("{at}/interpolation"),
                        format!("'{interpolation}' is not an interpolation"),
                    );
                }
                self.note(sampler.input, Usage::AnimationInput, &format!("{at}/input"));
                self.note(
                    sampler.output,
                    Usage::AnimationOutput,
                    &format!("{at}/output"),
                );
                let input = &doc[sampler.input];
                if input.component() != Some(Component::F32)
                    || input.element() != Some(Element::Scalar)
                {
                    self.add(
                        "ANIMATION_SAMPLER_INPUT_ACCESSOR_INVALID_FORMAT",
                        format!("{at}/input"),
                        format!("{} instead of SCALAR FLOAT", describe(input)),
                    );
                }
                if input.min.is_empty() || input.max.is_empty() {
                    self.add(
                        "ANIMATION_SAMPLER_INPUT_ACCESSOR_WITHOUT_BOUNDS",
                        format!("{at}/input"),
                        "min and max must be defined for animation times",
                    );
                }
                if interpolation == "CUBICSPLINE" && input.count < 2 {
                    self.add(
                        "ANIMATION_SAMPLER_INPUT_ACCESSOR_TOO_FEW_ELEMENTS",
                        format!("{at}/input"),
                        "cubic splines need at least 2 keyframes",
                    );
                }
                for (name, accessor) in [("input", input), ("output", &doc[sampler.output])] {
                    if accessor
                        .buffer_view
                        .is_some_and(|view| doc[view].byte_stride.is_some())
                    {
                        self.add(
                            "ANIMATION_SAMPLER_ACCESSOR_WITH_BYTESTRIDE",
                            format!("{at}/{name}"),
                            "animation data cannot have a byteStride",
                        );
                    }
                }
            }
            let mut targets: HashMap<(u32, &str), usize> = HashMap::new();
            for (c, channel) in animation.channels.iter().enumerate() {
                let at = format!("{at}/channels/{c}");
                let path = channel.target.path.as_str();
                if path.is_empty() {
                    self.add(
                        "UNDEFINED_PROPERTY",
                        format!("{at}/target"),
                        "'path' must be defined",
                    );
                    continue;
                }
                if path == "pointer" && self.pointer_animation {
                    if channel.target.node.is_some() {
                        self.add(
                            "KHR_ANIMATION_POINTER_ANIMATION_CHANNEL_TARGET_NODE",
                            format!("{at}/target/node"),
                            "a pointer channel must not have a node",
                        );
                    }
                    continue;
                }
                if !["translation", "rotation", "scale", "weights"].contains(&path) {
                    self.add(
                        "VALUE_NOT_IN_LIST",
                        format!("{at}/target/path"),
                        format!("'{path}' is not an animated property"),
                    );
                    continue;
                }
                let sampler = &animation.samplers[channel.sampler as usize];
                let output = &doc[sampler.output];
                let element = match path {
                    "rotation" => Element::Vec4,
                    "weights" => Element::Scalar,
                    _ => Element::Vec3,
                };
                let float = output.component() == Some(Component::F32);
                let small = output.is_normalized()
                    && !matches!(output.component(), Some(Component::U32) | None);
                let format = float || small && matches!(path, "rotation" | "weights");
                if output.element() != Some(element) || !format {
                    self.add(
                        "ANIMATION_SAMPLER_OUTPUT_ACCESSOR_INVALID_FORMAT",
                        format!("{at}/target/path"),
                        format!("{} is not a format for {path}", describe(output)),
                    );
                }
                let mut per_key = 1;
                if let Some(node) = channel.target.node {
                    if let Some(first) = targets.insert((node.raw(), path), c) {
                        self.add(
                            "ANIMATION_DUPLICATE_TARGETS",
                            format!("{at}/target"),
                            format!("channel {first} has the same target"),
                        );
                    }
                    let node = &doc[node];
                    if path == "weights" {
                        per_key = node
                            .mesh
                            .and_then(|mesh| doc[mesh].primitives.first())
                            .map_or(0, |p| p.targets.len() as u64);
                        if per_key == 0 {
                            self.add(
                                "ANIMATION_CHANNEL_TARGET_NODE_WEIGHTS_NO_MORPHS",
                                format!("{at}/target/path"),
                                "the node has no morph targets",
                            );
                            continue;
                        }
                    } else {
                        if node.matrix.is_some() {
                            self.add(
                                "ANIMATION_CHANNEL_TARGET_NODE_MATRIX",
                                format!("{at}/target/path"),
                                "the node has a matrix instead of separate properties",
                            );
                        }
                        if node.skin.is_some() {
                            self.add(
                                "ANIMATION_CHANNEL_TARGET_NODE_SKIN",
                                format!("{at}/target/path"),
                                "the transform of the node does not affect a skinned mesh",
                            );
                        }
                    }
                } else if path == "weights" {
                    continue;
                }
                if sampler.interpolation.as_deref() == Some("CUBICSPLINE") {
                    per_key *= 3;
                }
                let expected = doc[sampler.input].count.saturating_mul(per_key);
                if output.count != expected {
                    self.add(
                        "ANIMATION_SAMPLER_OUTPUT_ACCESSOR_INVALID_COUNT",
                        format!("{at}/sampler"),
                        format!("{} values instead of {expected}", output.count),
                    );
                }
            }
        }
    }

    fn images(&mut self) {
        let doc = self.doc;
        // Formats that need an extension on the texture that uses them.
        let mut enabled: HashMap<usize, BTreeSet<&str>> = HashMap::new();
        for texture in &doc.textures {
            for (name, mime) in [
                ("KHR_texture_basisu", "image/ktx2"),
                ("EXT_texture_webp", "image/webp"),
                ("EXT_texture_avif", "image/avif"),
                ("MSFT_texture_dds", "image/vnd-ms.dds"),
            ] {
                let source = texture
                    .extensions
                    .get(name)
                    .and_then(|payload| payload.get("source")?.as_u64());
                if let Some(source) = source {
                    enabled.entry(source as usize).or_default().insert(mime);
                }
            }
        }
        for (i, image) in doc.images.iter().enumerate() {
            let at = format!("/images/{i}");
            self.unexpected(&image.other, &at);
            if image.uri.is_some() == image.buffer_view.is_some() {
                self.add(
                    "ONE_OF_MISMATCH",
                    at,
                    "exactly one of uri and bufferView must be defined",
                );
                continue;
            }
            if let Some(uri) = &image.uri {
                self.uri(uri, &format!("{at}/uri"));
                if let Some(reason) = self.asset.missing_files.get(uri) {
                    self.add("IO_ERROR", format!("{at}/uri"), reason.clone());
                    continue;
                }
            }
            if let Some(view) = image.buffer_view {
                if image.mime_type.is_none() {
                    self.add(
                        "UNSATISFIED_DEPENDENCY",
                        format!("{at}/bufferView"),
                        "an image in a buffer view needs a mimeType",
                    );
                }
                if doc[view].byte_stride.is_some() {
                    self.add(
                        "IMAGE_BUFFER_VIEW_WITH_BYTESTRIDE",
                        format!("{at}/bufferView"),
                        "image data cannot have a byteStride",
                    );
                }
            }
            let bytes = match self.asset.image_bytes(Index::new(i as u32)) {
                Ok(bytes) => bytes,
                Err(error) => {
                    self.add("IMAGE_DATA_INVALID", at, error.to_string());
                    continue;
                }
            };
            let Some(actual) = sniff_image(&bytes) else {
                self.add(
                    "IMAGE_UNRECOGNIZED_FORMAT",
                    at,
                    "the image format is not recognised",
                );
                continue;
            };
            if let Some(declared) = &image.mime_type {
                if declared != actual {
                    self.add(
                        "IMAGE_MIME_TYPE_INVALID",
                        at.clone(),
                        format!("declared as {declared} but the data is {actual}"),
                    );
                }
            }
            let core = matches!(actual, "image/png" | "image/jpeg");
            let allowed = enabled.get(&i).is_some_and(|mimes| mimes.contains(actual));
            if !core && !allowed {
                self.add(
                    "IMAGE_NON_ENABLED_MIME_TYPE",
                    at.clone(),
                    format!("{actual} needs a texture extension"),
                );
            }
            match image_size(&bytes) {
                // Reading the size of these takes a parser of their container.
                None if actual == "image/avif" => {}
                None => self.add("IMAGE_DATA_INVALID", at, "the image header is damaged"),
                Some((width, height)) => {
                    if !width.is_power_of_two() || !height.is_power_of_two() {
                        self.add(
                            "IMAGE_NPOT_DIMENSIONS",
                            at,
                            format!("{width}x{height} is not a power of two"),
                        );
                    }
                }
            }
        }
    }
}

fn describe(accessor: &Accessor) -> String {
    let component = accessor.component().map_or("?", Component::name);
    let normalized = if accessor.is_normalized() {
        " normalized"
    } else {
        ""
    };
    format!("{} {component}{normalized}", accessor.kind)
}

/// Whether a column-major matrix is a product of translation, rotation and scale.
fn is_trs(matrix: &[f64; 16]) -> bool {
    let affine = matrix[3] == 0.0 && matrix[7] == 0.0 && matrix[11] == 0.0 && matrix[15] == 1.0;
    let column = |c: usize| [matrix[c * 4], matrix[c * 4 + 1], matrix[c * 4 + 2]];
    let dot = |a: [f64; 3], b: [f64; 3]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
    let columns = [column(0), column(1), column(2)];
    let lengths = columns.map(|c| dot(c, c).sqrt());
    let square = |a: usize, b: usize| {
        let product = lengths[a] * lengths[b];
        product == 0.0 || (dot(columns[a], columns[b]) / product).abs() < 5e-4
    };
    affine && lengths.iter().all(|l| l.is_finite()) && square(0, 1) && square(0, 2) && square(1, 2)
}

impl Asset {
    /// Checks accessor contents. `usage` avoids recomputing the uses.
    fn data(&self, report: &mut Report, usage: Option<HashMap<usize, Usage>>) {
        let doc = &self.document;
        let usage = usage.unwrap_or_else(|| usages(doc));
        let bad_layout: BTreeSet<usize> = report
            .issues
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
            .filter_map(|issue| {
                let rest = issue.pointer.strip_prefix("/accessors/")?;
                rest.split('/').next()?.parse().ok()
            })
            .collect();
        // Which checks each vertex attribute needs; an accessor can be shared.
        let mut semantics: HashMap<usize, BTreeSet<&str>> = HashMap::new();
        for primitive in doc.meshes.iter().flat_map(|mesh| &mesh.primitives) {
            for (name, accessor) in &primitive.attributes {
                semantics
                    .entry(accessor.get())
                    .or_default()
                    .insert(name.as_str());
            }
        }
        let mut rotations = BTreeSet::new();
        for animation in &doc.animations {
            for channel in &animation.channels {
                if channel.target.path != "rotation" {
                    continue;
                }
                if let Some(sampler) = animation.samplers.get(channel.sampler as usize) {
                    if sampler.interpolation.as_deref() != Some("CUBICSPLINE") {
                        rotations.insert(sampler.output.get());
                    }
                }
            }
        }
        let mut budget = Budget::new(self);
        for (i, accessor) in doc.accessors.iter().enumerate() {
            if bad_layout.contains(&i) || accessor.count == 0 {
                continue;
            }
            let index = Index::new(i as u32);
            let at = format!("/accessors/{i}");
            let read = self
                .format(index)
                .and_then(|format| Ok((format, self.packed(index)?)));
            let (format, packed) = match read {
                Ok(read) => read,
                Err(error) => {
                    report.add("KIT_ACCESSOR_UNREADABLE", at, error.to_string());
                    continue;
                }
            };
            if let Err(error) = budget.spend(packed.len()) {
                report.add("KIT_ACCESSOR_UNREADABLE", at, error.to_string());
                return;
            }
            self.sparse_order(accessor, &at, report);
            bounds(accessor, format, &packed, &at, report);
            if format.component == Component::F32 {
                let bad = packed
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .filter(|bytes| !f32::from_le_bytes(**bytes).is_finite())
                    .count();
                if bad > 0 {
                    report.add(
                        "ACCESSOR_INVALID_FLOAT",
                        at.clone(),
                        format!("{bad} values are infinite or not a number"),
                    );
                    continue;
                }
            }
            let Ok(values) = self.read_floats(index) else {
                continue;
            };
            match usage.get(&i) {
                Some(Usage::AnimationInput) => times(&values, &at, report),
                Some(Usage::InverseBind) => {
                    let bad = values
                        .as_chunks::<16>()
                        .0
                        .iter()
                        .filter(|m| [m[3], m[7], m[11], m[15]] != [0.0, 0.0, 0.0, 1.0])
                        .count();
                    if bad > 0 {
                        report.add(
                            "ACCESSOR_INVALID_IBM",
                            at.clone(),
                            format!("the last row of {bad} matrices is not [0, 0, 0, 1]"),
                        );
                    }
                }
                Some(Usage::AnimationOutput) if rotations.contains(&i) => {
                    unit::<4>(
                        &values,
                        UNIT_VEC4,
                        "ACCESSOR_ANIMATION_SAMPLER_OUTPUT_NON_NORMALIZED_QUATERNION",
                        &at,
                        report,
                    );
                }
                Some(Usage::Attribute) => {
                    for semantic in semantics.get(&i).into_iter().flatten() {
                        attribute_values(semantic, format, &values, &at, report);
                    }
                }
                _ => {}
            }
        }
        let mut faults = HashMap::new();
        for (m, mesh) in doc.meshes.iter().enumerate() {
            for (p, primitive) in mesh.primitives.iter().enumerate() {
                let at = format!("/meshes/{m}/primitives/{p}/indices");
                if let Err(error) = self.indices(primitive, &at, &mut faults, &mut budget, report) {
                    report.add("KIT_ACCESSOR_UNREADABLE", at, error.to_string());
                    return;
                }
            }
        }
        if let Err(error) = self.joints(&mut budget, report) {
            report.add("KIT_ACCESSOR_UNREADABLE", "/skins", error.to_string());
            return;
        }
        let placeholder = placeholders(doc);
        let used: BTreeSet<usize> = doc.buffer_views.iter().map(|v| v.buffer.get()).collect();
        for (i, buffer) in doc.buffers.iter().enumerate() {
            let have = self.buffers.get(i).map_or(0, |data| data.len() as u64);
            if have == 0 && buffer.uri.is_none() {
                if !placeholder[i] && used.contains(&i) {
                    report.add(
                        "BUFFER_MISSING_GLB_DATA",
                        format!("/buffers/{i}"),
                        "the buffer has neither a URI nor a GLB binary chunk",
                    );
                }
            } else if have < buffer.byte_length {
                report.add(
                    "BUFFER_BYTE_LENGTH_MISMATCH",
                    format!("/buffers/{i}"),
                    format!("{have} bytes instead of {}", buffer.byte_length),
                );
            }
        }
    }

    fn sparse_order(&self, accessor: &Accessor, at: &str, report: &mut Report) {
        let Some(sparse) = &accessor.sparse else {
            return;
        };
        let Some(component) = Component::from_gl(sparse.indices.component_type) else {
            return;
        };
        let Ok(bytes) = self.view_bytes(sparse.indices.buffer_view) else {
            return;
        };
        let start = sparse.indices.byte_offset.unwrap_or(0) as usize;
        let mut last = None;
        for raw in bytes
            .get(start..)
            .unwrap_or_default()
            .chunks_exact(component.size())
            .take(sparse.count as usize)
        {
            let value = raw
                .iter()
                .rev()
                .fold(0u32, |value, byte| value << 8 | u32::from(*byte));
            if last.is_some_and(|last| value <= last) {
                report.add(
                    "ACCESSOR_SPARSE_INDICES_NON_INCREASING",
                    format!("{at}/sparse/indices"),
                    format!("index {value} does not follow the previous one"),
                );
                return;
            }
            last = Some(value);
        }
    }

    /// Checks the indices of a primitive. `known` holds what was found for an
    /// accessor and a number of vertices, which many primitives may share.
    fn indices(
        &self,
        primitive: &Primitive,
        at: &str,
        known: &mut HashMap<(usize, u64), IndexFaults>,
        budget: &mut Budget,
        report: &mut Report,
    ) -> crate::Result<()> {
        let Some(index) = primitive.indices else {
            return Ok(());
        };
        let vertices = primitive
            .attributes
            .first()
            .and_then(|(_, accessor)| self.document.get(*accessor).ok())
            .map_or(0, |accessor| accessor.count);
        let restart = match self.document.get(index)?.component() {
            Some(Component::U8) => u32::from(u8::MAX),
            Some(Component::U16) => u32::from(u16::MAX),
            _ => u32::MAX,
        };
        let key = (index.get(), vertices);
        let faults = match known.get(&key) {
            Some(faults) => *faults,
            None => {
                let Ok(indices) = self.read_integers(index) else {
                    return Ok(());
                };
                budget.spend(indices.len())?;
                let outside = |index: &&u32| u64::from(**index) >= vertices && **index != restart;
                let triangles = indices.as_chunks::<3>().0;
                let flat = |[a, b, c]: &&[u32; 3]| a == b || b == c || a == c;
                let faults = IndexFaults {
                    restarts: indices.iter().filter(|index| **index == restart).count(),
                    outside: indices.iter().filter(outside).count(),
                    flat: triangles.iter().filter(flat).count(),
                    triangles: triangles.len(),
                };
                known.insert(key, faults);
                faults
            }
        };
        if faults.restarts > 0 {
            report.add(
                "ACCESSOR_INDEX_PRIMITIVE_RESTART",
                at,
                format!(
                    "{} indices have the primitive restart value {restart}",
                    faults.restarts
                ),
            );
        }
        if faults.outside > 0 {
            report.add(
                "ACCESSOR_INDEX_OOB",
                at,
                format!("{} indices exceed the {vertices} vertices", faults.outside),
            );
        }
        if primitive.topology() == Some(Topology::Triangles) && faults.flat > 0 {
            report.add(
                "ACCESSOR_INDEX_TRIANGLE_DEGENERATE",
                at,
                format!(
                    "{} of {} triangles are degenerate",
                    faults.flat, faults.triangles
                ),
            );
        }
        Ok(())
    }

    fn joints(&self, budget: &mut Budget, report: &mut Report) -> crate::Result<()> {
        let doc = &self.document;
        let mut done = BTreeSet::new();
        for node in &doc.nodes {
            let (Some(mesh), Some(skin)) = (node.mesh, node.skin) else {
                continue;
            };
            if !done.insert((mesh, skin)) {
                continue;
            }
            let joint_count = doc[skin].joints.len() as u32;
            for (p, primitive) in doc[mesh].primitives.iter().enumerate() {
                let at = format!("/meshes/{}/primitives/{p}/attributes", mesh.raw());
                let mut sets = Vec::new();
                for set in 0.. {
                    let (Some(joints), Some(weights)) = (
                        primitive.attributes.get(&format!("JOINTS_{set}")),
                        primitive.attributes.get(&format!("WEIGHTS_{set}")),
                    ) else {
                        break;
                    };
                    let (Ok(joints), Ok(weights)) =
                        (self.read_integers(*joints), self.read_floats(*weights))
                    else {
                        break;
                    };
                    budget.spend(joints.len() + weights.len())?;
                    sets.push((joints, weights));
                }
                let vertices = sets
                    .iter()
                    .map(|(joints, weights)| joints.len().min(weights.len()) / 4)
                    .min()
                    .unwrap_or(0);
                let (mut outside, mut idle, mut twice, mut off) = (0, 0, 0, 0);
                let mut bound = Vec::new();
                for vertex in 0..vertices {
                    bound.clear();
                    let mut sum = 0.0f32;
                    for (joints, weights) in &sets {
                        for slot in vertex * 4..vertex * 4 + 4 {
                            let (joint, weight) = (joints[slot], weights[slot]);
                            outside += usize::from(joint >= joint_count);
                            if weight == 0.0 {
                                idle += usize::from(joint != 0);
                            } else {
                                twice += usize::from(bound.contains(&joint));
                                bound.push(joint);
                                sum += weight;
                            }
                        }
                    }
                    // The tolerance of the Khronos validator: rounding of the sum only.
                    let error = (sum - 1.0).abs();
                    off += usize::from(error.is_nan() || error > 2e-7 * bound.len() as f32);
                }
                if outside > 0 {
                    report.add(
                        "ACCESSOR_JOINTS_INDEX_OOB",
                        format!("{at}/JOINTS_0"),
                        format!(
                            "{outside} joints exceed the {joint_count} of skin {}",
                            skin.raw()
                        ),
                    );
                }
                if idle > 0 {
                    report.add(
                        "ACCESSOR_JOINTS_USED_ZERO_WEIGHT",
                        format!("{at}/JOINTS_0"),
                        format!("{idle} joints have no weight but are not 0"),
                    );
                }
                if twice > 0 {
                    report.add(
                        "ACCESSOR_JOINTS_INDEX_DUPLICATE",
                        format!("{at}/JOINTS_0"),
                        format!("{twice} influences repeat a joint of the same vertex"),
                    );
                }
                if off > 0 {
                    report.add(
                        "ACCESSOR_WEIGHTS_NON_NORMALIZED",
                        format!("{at}/WEIGHTS_0"),
                        format!("the weights of {off} vertices do not add up to 1"),
                    );
                }
            }
        }
        Ok(())
    }
}

/// What is wrong with an index accessor for a number of vertices.
#[derive(Clone, Copy)]
struct IndexFaults {
    restarts: usize,
    outside: usize,
    flat: usize,
    triangles: usize,
}

fn usages(doc: &Document) -> HashMap<usize, Usage> {
    let mut usage = HashMap::new();
    for primitive in doc.meshes.iter().flat_map(|mesh| &mesh.primitives) {
        let attributes = primitive.attributes.values();
        for accessor in attributes.chain(primitive.targets.iter().flat_map(|t| t.values())) {
            usage.insert(accessor.get(), Usage::Attribute);
        }
        if let Some(indices) = primitive.indices {
            usage.insert(indices.get(), Usage::Indices);
        }
    }
    for skin in &doc.skins {
        if let Some(matrices) = skin.inverse_bind_matrices {
            usage.insert(matrices.get(), Usage::InverseBind);
        }
    }
    for sampler in doc
        .animations
        .iter()
        .flat_map(|animation| &animation.samplers)
    {
        usage.insert(sampler.input.get(), Usage::AnimationInput);
        usage.insert(sampler.output.get(), Usage::AnimationOutput);
    }
    usage
}

fn bounds(accessor: &Accessor, format: Format, packed: &[u8], at: &str, report: &mut Report) {
    if accessor.min.is_empty() && accessor.max.is_empty() {
        return;
    }
    let (min, max) = component_bounds(format, packed);
    let float = format.component == Component::F32;
    let stored = |value: f64| {
        if float {
            f64::from(value as f32)
        } else {
            value
        }
    };
    for (name, code, declared, actual) in [
        ("min", "ACCESSOR_MIN_MISMATCH", &accessor.min, min),
        ("max", "ACCESSOR_MAX_MISMATCH", &accessor.max, max),
    ] {
        for (component, (declared, actual)) in declared.iter().zip(actual).enumerate() {
            let declared = &stored(*declared);
            let outside = if name == "min" {
                actual < *declared
            } else {
                actual > *declared
            };
            if outside {
                report.add(
                    if name == "min" {
                        "ACCESSOR_ELEMENT_OUT_OF_MIN_BOUND"
                    } else {
                        "ACCESSOR_ELEMENT_OUT_OF_MAX_BOUND"
                    },
                    format!("{at}/{name}/{component}"),
                    format!("the data reaches {actual}, beyond the declared {declared}"),
                );
            }
            if *declared != actual && actual.is_finite() {
                report.add(
                    code,
                    format!("{at}/{name}/{component}"),
                    format!("declared {declared}, the data has {actual}"),
                );
            }
        }
    }
}

fn times(values: &[f32], at: &str, report: &mut Report) {
    if let Some(negative) = values.iter().find(|time| **time < 0.0) {
        report.add(
            "ACCESSOR_ANIMATION_INPUT_NEGATIVE",
            at,
            format!("the time {negative} is negative"),
        );
    }
    let disorder = values.windows(2).filter(|pair| pair[1] <= pair[0]).count();
    if disorder > 0 {
        report.add(
            "ACCESSOR_ANIMATION_INPUT_NON_INCREASING",
            at,
            format!("{disorder} times do not follow the previous one"),
        );
    }
}

fn unit<const N: usize>(
    values: &[f32],
    tolerance: f32,
    code: &'static str,
    at: &str,
    report: &mut Report,
) {
    let off = values
        .as_chunks::<N>()
        .0
        .iter()
        .filter(|vector| {
            let length = vector[..N.min(4)].iter().map(|v| v * v).sum::<f32>().sqrt();
            (length - 1.0).abs() > tolerance
        })
        .count();
    if off > 0 {
        report.add(code, at, format!("{off} vectors are not of unit length"));
    }
}

fn attribute_values(semantic: &str, format: Format, values: &[f32], at: &str, report: &mut Report) {
    match semantic {
        "NORMAL" => unit::<3>(values, UNIT_VEC3, "ACCESSOR_VECTOR3_NON_UNIT", at, report),
        "TANGENT" if format.element == Element::Vec4 => {
            let tangents = values.as_chunks::<4>().0;
            let directions: Vec<f32> = tangents.iter().flat_map(|t| [t[0], t[1], t[2]]).collect();
            unit::<3>(
                &directions,
                UNIT_VEC3,
                "ACCESSOR_VECTOR3_NON_UNIT",
                at,
                report,
            );
            let signs = tangents.iter().filter(|t| t[3].abs() != 1.0).count();
            if signs > 0 {
                report.add(
                    "ACCESSOR_INVALID_SIGN",
                    at,
                    format!("the w of {signs} tangents is neither 1 nor -1"),
                );
            }
        }
        _ if semantic.starts_with("COLOR_") && format.component == Component::F32 => {
            let off = values.iter().filter(|v| !(0.0..=1.0).contains(*v)).count();
            if off > 0 {
                report.add(
                    "ACCESSOR_NON_CLAMPED",
                    at,
                    format!("{off} colour values are outside 0 to 1"),
                );
            }
        }
        _ if semantic.starts_with("WEIGHTS_") => {
            let negative = values.iter().filter(|value| **value < 0.0).count();
            if negative > 0 {
                report.add(
                    "ACCESSOR_WEIGHTS_NEGATIVE",
                    at,
                    format!("{negative} weights are negative"),
                );
            }
        }
        _ => {}
    }
}
