//! Fewer draw calls: joining still meshes and instancing repeated ones.

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::json;

use crate::accessor::{pack_indices, Format};
use crate::asset::Asset;
use crate::error::{invalid, Error, Result};
use crate::model::*;
use crate::refs::Kind;

const INSTANCING: &str = "EXT_mesh_gpu_instancing";
const VARIANTS: &str = "KHR_materials_variants";

/// What [`Asset::join_meshes`] may join.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JoinOptions {
    /// Leaves nodes that have a name as they are, so that a program can still
    /// find and move them.
    pub keep_named: bool,
    /// Most vertices of a joined mesh. Larger groups become several meshes of
    /// neighbouring parts, which a renderer can still skip when out of view.
    pub max_vertices: usize,
    /// A mesh that several nodes show has to be copied for each of them. That
    /// is done up to this many vertices.
    pub max_copied_vertices: usize,
}

impl Default for JoinOptions {
    /// Joins named nodes too, up to what 16-bit indices reach.
    fn default() -> Self {
        Self {
            keep_named: false,
            max_vertices: 65_535,
            max_copied_vertices: 1_000,
        }
    }
}

/// A node that shows a mesh and never moves relative to its scene.
struct Still {
    node: usize,
    mesh: usize,
    world: [f64; 16],
}

/// The triangles of a primitive with only the vertices they use.
struct Part {
    vertices: Vec<u32>,
    triangles: Vec<u32>,
    low: [f32; 3],
    high: [f32; 3],
}

/// Primitives that can be drawn together: material, variants, attributes.
type Group = (Option<u32>, String, Vec<(String, Format)>);

/// A primitive of a node that joins a group.
struct Piece {
    mesh: usize,
    primitive: usize,
    world: [f64; 16],
    center: [f64; 3],
}

impl Asset {
    /// Joins triangle meshes that share a material and never move into larger
    /// ones, and returns how many draw calls that saves. Joined meshes are in
    /// the space of the scene. Nodes that are left empty are removed, and so
    /// is everything else nothing uses; see [`Asset::prune`].
    ///
    /// Left alone are nodes that are animated, are joints or are named by an
    /// extension, everything below them, and meshes with skins, morph
    /// targets, extras, blended materials, or materials with a thickness,
    /// which depends on the scale of the node.
    ///
    /// Refuses compressed assets and those with unknown extensions that may
    /// hold indices.
    pub fn join_meshes(&mut self, options: &JoinOptions) -> Result<usize> {
        self.ready_to_batch()?;
        let mut saved = 0;
        let mut parts: BTreeMap<(usize, usize), Part> = BTreeMap::new();
        let mut keys: BTreeMap<usize, Vec<Group>> = BTreeMap::new();
        let mut taken = Vec::new();
        let mut output = 0usize;
        for scene in 0..self.document.scenes.len() {
            let mut still = self.still_nodes(scene)?;
            still.retain(|item| !self.has_thickness(&self.document.meshes[item.mesh]));
            if options.keep_named {
                still.retain(|s| self.document.nodes[s.node].name.is_none());
            }
            let mut shown: HashMap<usize, usize> = HashMap::new();
            for node in &self.document.nodes {
                if let Some(mesh) = node.mesh {
                    *shown.entry(mesh.get()).or_default() += 1;
                }
            }
            // Meshes that may be copied as often as they are shown.
            let mut fitting = Vec::new();
            for item in still {
                if let Entry::Vacant(entry) = keys.entry(item.mesh) {
                    let groups = entry.insert(self.groups_of(item.mesh)?);
                    for primitive in 0..groups.len() {
                        parts.insert((item.mesh, primitive), self.part(item.mesh, primitive)?);
                    }
                }
                if keys[&item.mesh].is_empty() {
                    continue;
                }
                let own = || parts.range((item.mesh, 0)..=(item.mesh, usize::MAX));
                let vertices: usize = own().map(|(_, part)| part.vertices.len()).sum();
                let finite = own().all(|(_, part)| {
                    [part.low, part.high].iter().all(|corner| {
                        let place = transform_point(&item.world, corner.map(f64::from));
                        place.iter().all(|value| (*value as f32).is_finite())
                    })
                });
                let copied = shown.get(&item.mesh).is_some_and(|count| *count > 1);
                if finite && (!copied || vertices <= options.max_copied_vertices) {
                    fitting.push(item);
                }
            }
            let mut sizes: HashMap<&Group, usize> = HashMap::new();
            for item in &fitting {
                for key in &keys[&item.mesh] {
                    *sizes.entry(key).or_default() += 1;
                }
            }
            let mut groups: Vec<(&Group, Vec<Piece>)> = Vec::new();
            let mut places: HashMap<&Group, usize> = HashMap::new();
            for item in &fitting {
                let own = &keys[&item.mesh];
                if own.iter().all(|key| sizes[key] < 2) {
                    continue;
                }
                taken.push(item.node);
                saved += own.len();
                for (primitive, key) in own.iter().enumerate() {
                    let part = &parts[&(item.mesh, primitive)];
                    let middle = std::array::from_fn(|axis| {
                        (f64::from(part.low[axis]) + f64::from(part.high[axis])) / 2.0
                    });
                    let place = *places.entry(key).or_insert_with(|| {
                        groups.push((key, Vec::new()));
                        groups.len() - 1
                    });
                    groups[place].1.push(Piece {
                        mesh: item.mesh,
                        primitive,
                        world: item.world,
                        center: transform_point(&item.world, middle),
                    });
                }
            }
            for (key, mut pieces) in groups {
                order_by_place(&mut pieces);
                let mut start = 0;
                while start < pieces.len() {
                    let mut end = start;
                    let mut vertices = 0;
                    while let Some(piece) = pieces.get(end) {
                        let more = parts[&(piece.mesh, piece.primitive)].vertices.len();
                        if end > start && vertices + more > options.max_vertices {
                            break;
                        }
                        vertices += more;
                        end += 1;
                    }
                    let width: usize = key.2.iter().map(|(_, format)| format.size()).sum();
                    output = output.saturating_add(vertices.saturating_mul(width));
                    if output > self.limits.max_decoded_bytes {
                        return Err(Error::Limit(
                            "the joined meshes would exceed the decode limit".into(),
                        ));
                    }
                    let node = self.join(key, &pieces[start..end], &parts)?;
                    self.document.scenes[scene].nodes.push(node);
                    saved -= 1;
                    start = end;
                }
            }
        }
        self.empty(&taken)?;
        Ok(saved)
    }

    /// Draws meshes that at least `least` still nodes show with
    /// `EXT_mesh_gpu_instancing`, which readers must then support, and returns
    /// how many draw calls that saves. The data stays as small as it was.
    /// Empty nodes are removed as in [`Asset::join_meshes`], and the same
    /// nodes and materials are left alone, except that meshes may have extras
    /// and that materials may have a thickness where no node is scaled.
    /// Mirrored and sheared nodes are left alone too.
    pub fn instance_meshes(&mut self, least: usize) -> Result<usize> {
        self.ready_to_batch()?;
        let mut saved = 0;
        let mut taken = Vec::new();
        for scene in 0..self.document.scenes.len() {
            let mut shown: BTreeMap<usize, Vec<(usize, Placement)>> = BTreeMap::new();
            for item in self.still_nodes(scene)? {
                let Some(placement) = decompose(&item.world) else {
                    continue;
                };
                let scaled = placement.scale.iter().any(|s| (s - 1.0).abs() > 1e-5);
                if !(scaled && self.has_thickness(&self.document.meshes[item.mesh])) {
                    let list = shown.entry(item.mesh).or_default();
                    list.push((item.node, placement));
                }
            }
            for (mesh, list) in shown {
                if list.len() < least.max(2) {
                    continue;
                }
                let translations: Vec<_> = list.iter().map(|(_, p)| p.translation).collect();
                let rotations: Vec<_> = list.iter().map(|(_, p)| p.rotation).collect();
                let scales: Vec<_> = list.iter().map(|(_, p)| p.scale).collect();
                let mut attributes = Object::new();
                let accessor = self.add_vectors(&translations, None, true)?;
                attributes.insert("TRANSLATION".into(), accessor.raw().into());
                if rotations.iter().any(|r| *r != [0.0, 0.0, 0.0, 1.0]) {
                    let accessor = self.add_vectors(&rotations, None, false)?;
                    attributes.insert("ROTATION".into(), accessor.raw().into());
                }
                if scales.iter().any(|s| *s != [1.0; 3]) {
                    let accessor = self.add_vectors(&scales, None, false)?;
                    attributes.insert("SCALE".into(), accessor.raw().into());
                }
                let mut node = Node {
                    name: self.document.meshes[mesh].name.clone(),
                    mesh: Some(Index::new(mesh as u32)),
                    ..Node::default()
                };
                let payload = json!({ "attributes": attributes });
                node.extensions.insert(INSTANCING.into(), payload);
                let node = self.document.push(node);
                self.document.scenes[scene].nodes.push(node);
                self.document.use_extension(INSTANCING, true);
                saved += (list.len() - 1) * self.document.meshes[mesh].primitives.len();
                taken.extend(list.iter().map(|(node, _)| *node));
            }
        }
        self.empty(&taken)?;
        Ok(saved)
    }

    fn ready_to_batch(&mut self) -> Result<()> {
        if self.is_compressed() {
            return Err(Error::Unsupported(
                "decompress the asset before joining meshes".into(),
            ));
        }
        let unknown = self.document.unknown_index_extensions();
        if !unknown.is_empty() {
            return Err(Error::UnknownExtensions(unknown));
        }
        match self.document.dangling_index() {
            Some(place) => Err(invalid(format!("{place} points at nothing"))),
            None => Ok(()),
        }
    }

    /// Nodes that something other than their parent or a scene points at.
    fn pinned_nodes(&mut self) -> Vec<bool> {
        let mut pinned = vec![false; self.document.nodes.len()];
        self.document.visit_refs(&mut |kind, index, pointer| {
            let place = pointer.starts_with("/scenes/")
                || (pointer.starts_with("/nodes/") && pointer.contains("/children/"));
            if kind == Kind::Node && !place {
                pinned[*index as usize] = true;
            }
        });
        pinned
    }

    /// The nodes of a scene, and of no other, whose mesh can be drawn from
    /// another place in the hierarchy.
    fn still_nodes(&mut self, scene: usize) -> Result<Vec<Still>> {
        let mut blocked = self.pinned_nodes();
        for (node, blocked) in self.document.nodes.iter().zip(&mut blocked) {
            // A light does not change how the nodes below it are drawn.
            let harmless = |name: &String| name == "KHR_lights_punctual";
            *blocked |= !node.extensions.keys().all(harmless);
        }
        let mut found = Vec::new();
        for (index, item) in self.document.scenes.iter().enumerate() {
            // Children come after their parents and inherit what blocks them.
            let mut seen = vec![false; self.document.nodes.len()];
            let mut open: Vec<_> = item.nodes.iter().map(|n| (*n, IDENTITY, false)).collect();
            while let Some((id, parent, inherited)) = open.pop() {
                if std::mem::replace(&mut seen[id.get()], true) {
                    return Err(invalid(format!("node {} has two parents", id.raw())));
                }
                let node = &self.document[id];
                let world = multiply(&parent, &node.local_matrix());
                let stuck = inherited || blocked[id.get()];
                open.extend(node.children.iter().map(|child| (*child, world, stuck)));
                if index != scene {
                    blocked[id.get()] = true;
                } else if let (Some(mesh), None, false) = (node.mesh, node.skin, stuck) {
                    found.push(Still {
                        node: id.get(),
                        mesh: mesh.get(),
                        world,
                    });
                }
            }
        }
        found.retain(|item| {
            !blocked[item.node]
                && item.world.iter().all(|value| value.is_finite())
                && self.is_plain(&self.document.meshes[item.mesh])
        });
        // The stack visits siblings backwards.
        found.sort_by_key(|item| item.node);
        Ok(found)
    }

    /// The materials of a primitive, those of its variants included.
    fn materials_of(&self, primitive: &Primitive) -> Vec<Option<&Material>> {
        let variants = primitive.extensions.get(VARIANTS);
        let mappings = variants.and_then(|v| v.get("mappings")?.as_array());
        let others = mappings.into_iter().flatten();
        let others = others.filter_map(|m| Some(m.get("material")?.as_u64()? as usize));
        let own = primitive.material.map(Index::get);
        let all = own.into_iter().chain(others);
        all.map(|index| self.document.materials.get(index))
            .collect()
    }

    /// Whether a material has a thickness, which grows with the node's scale.
    fn has_thickness(&self, mesh: &Mesh) -> bool {
        let mut materials = mesh.primitives.iter().flat_map(|p| self.materials_of(p));
        materials.any(|material| {
            material.is_some_and(|m| m.extensions.contains_key("KHR_materials_volume"))
        })
    }

    /// Whether every primitive draws the same from any node of the same scale
    /// and in any order.
    fn is_plain(&self, mesh: &Mesh) -> bool {
        let steady = |material: Option<&Material>| {
            material.is_some_and(|m| m.alpha_mode.as_deref() != Some("BLEND"))
        };
        !mesh.primitives.is_empty()
            && mesh.extensions.is_empty()
            && mesh.primitives.iter().all(|primitive| {
                primitive.targets.is_empty()
                    && primitive.extensions.keys().all(|name| name == VARIANTS)
                    && primitive.attributes.contains_key("POSITION")
                    && self.materials_of(primitive).into_iter().all(steady)
            })
    }

    /// The group of each primitive; none when one of them cannot be joined.
    fn groups_of(&self, mesh: usize) -> Result<Vec<Group>> {
        let mesh = &self.document.meshes[mesh];
        let mut groups = Vec::with_capacity(mesh.primitives.len());
        for primitive in &mesh.primitives {
            let triangles = matches!(
                primitive.topology(),
                Some(Topology::Triangles | Topology::TriangleStrip | Topology::TriangleFan)
            );
            if !triangles || primitive.extras.is_some() || mesh.extras.is_some() {
                return Ok(Vec::new());
            }
            let mut attributes = Vec::with_capacity(primitive.attributes.len());
            for (name, accessor) in &primitive.attributes {
                attributes.push((name.clone(), self.format(*accessor)?));
            }
            attributes.sort_by(|a, b| a.0.cmp(&b.0));
            let variants = serde_json::to_string(&primitive.extensions)?;
            groups.push((primitive.material.map(Index::raw), variants, attributes));
        }
        Ok(groups)
    }

    fn part(&self, mesh: usize, primitive: usize) -> Result<Part> {
        let primitive = &self.document.meshes[mesh].primitives[primitive];
        let positions = self.read_vectors::<3>(primitive.attributes["POSITION"])?;
        let mut triangles = self.read_triangles(primitive)?.unwrap_or_default();
        let mut vertices = Vec::new();
        let mut map = vec![u32::MAX; positions.len()];
        let (mut low, mut high) = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        for index in &mut triangles {
            let position = positions
                .get(*index as usize)
                .ok_or_else(|| invalid("the attributes of a primitive differ in length"))?;
            let slot = &mut map[*index as usize];
            if *slot == u32::MAX {
                *slot = vertices.len() as u32;
                vertices.push(*index);
                for axis in 0..3 {
                    low[axis] = low[axis].min(position[axis]);
                    high[axis] = high[axis].max(position[axis]);
                }
            }
            *index = *slot;
        }
        if vertices.is_empty() {
            (low, high) = ([0.0; 3], [0.0; 3]);
        }
        Ok(Part {
            vertices,
            triangles,
            low,
            high,
        })
    }

    /// Writes one joined mesh and the node that shows it.
    fn join(
        &mut self,
        (material, _, attributes): &Group,
        pieces: &[Piece],
        parts: &BTreeMap<(usize, usize), Part>,
    ) -> Result<Index<Node>> {
        // Coordinates around the middle keep their precision in large scenes.
        let mut origin = [0.0f64; 3];
        for piece in pieces {
            for axis in 0..3 {
                origin[axis] += piece.center[axis] / pieces.len() as f64;
            }
        }
        let origin = origin.map(|value| f64::from(value as f32));
        let first = &self.document.meshes[pieces[0].mesh].primitives[pieces[0].primitive];
        let mut joined = Primitive {
            material: first.material,
            extensions: first.extensions.clone(),
            ..Primitive::default()
        };
        let mut indices = Vec::new();
        let mut base = 0;
        for piece in pieces {
            let part = &parts[&(piece.mesh, piece.primitive)];
            // Mirroring turns triangles inside out.
            let mirrored = determinant(&piece.world) < 0.0;
            for triangle in part.triangles.as_chunks::<3>().0 {
                let [a, b, c] = triangle.map(|index| index + base);
                indices.extend(if mirrored { [a, c, b] } else { [a, b, c] });
            }
            base += part.vertices.len() as u32;
        }
        for (name, format) in attributes {
            let mut bytes = Vec::new();
            for piece in pieces {
                let part = &parts[&(piece.mesh, piece.primitive)];
                let source = &self.document.meshes[piece.mesh].primitives[piece.primitive];
                let accessor = source.attributes[name.as_str()];
                self.append(name, accessor, piece, part, origin, &mut bytes)?;
            }
            let float = matches!(name.as_str(), "POSITION" | "NORMAL" | "TANGENT");
            let format = Format {
                component: if float {
                    Component::F32
                } else {
                    format.component
                },
                normalized: format.normalized && !float,
                ..*format
            };
            let bounds = name == "POSITION";
            let accessor = self.add_accessor(format, &bytes, Some(ARRAY_BUFFER), bounds)?;
            joined.attributes.insert(name.clone(), accessor);
        }
        let (format, bytes) = pack_indices(&indices);
        let accessor = self.add_accessor(format, &bytes, Some(ELEMENT_ARRAY_BUFFER), false)?;
        joined.indices = Some(accessor);
        let material = material.and_then(|m| self.document.materials.get(m as usize));
        let name = match material.and_then(|m| m.name.as_deref()) {
            Some(material) => format!("joined_{material}"),
            None => "joined".to_owned(),
        };
        let mesh = self.document.push(Mesh {
            name: Some(name.clone()),
            primitives: vec![joined],
            ..Mesh::default()
        });
        Ok(self.document.push(Node {
            name: Some(name),
            mesh: Some(mesh),
            translation: (origin != [0.0; 3]).then_some(origin),
            ..Node::default()
        }))
    }

    /// Appends one attribute of the used vertices, moved to the scene.
    fn append(
        &self,
        name: &str,
        accessor: Index<Accessor>,
        piece: &Piece,
        part: &Part,
        origin: [f64; 3],
        bytes: &mut Vec<u8>,
    ) -> Result<()> {
        let short = || invalid("the attributes of a primitive differ in length");
        let mut push = |values: &[f64]| {
            bytes.extend(values.iter().flat_map(|v| (*v as f32).to_le_bytes()));
        };
        match name {
            "POSITION" => {
                let positions = self.read_vectors::<3>(accessor)?;
                for vertex in &part.vertices {
                    let position = positions.get(*vertex as usize).ok_or_else(short)?;
                    let [x, y, z] = transform_point(&piece.world, position.map(f64::from));
                    push(&[x - origin[0], y - origin[1], z - origin[2]]);
                }
            }
            "NORMAL" => {
                let normals = self.read_vectors::<3>(accessor)?;
                let turn = cofactors(&piece.world);
                for vertex in &part.vertices {
                    let normal = normals.get(*vertex as usize).ok_or_else(short)?;
                    push(&direction(&turn, normal.map(f64::from)));
                }
            }
            "TANGENT" => {
                let tangents = self.read_vectors::<4>(accessor)?;
                let world = &piece.world;
                let turn: [f64; 9] = std::array::from_fn(|i| world[i / 3 * 4 + i % 3]);
                let side = if determinant(world) < 0.0 { -1.0 } else { 1.0 };
                for vertex in &part.vertices {
                    let [x, y, z, w] = *tangents.get(*vertex as usize).ok_or_else(short)?;
                    let [x, y, z] = direction(&turn, [x, y, z].map(f64::from));
                    push(&[x, y, z, f64::from(w) * side]);
                }
            }
            _ => {
                let size = self.format(accessor)?.size();
                let data = self.packed(accessor)?;
                for vertex in &part.vertices {
                    let start = *vertex as usize * size;
                    bytes.extend_from_slice(data.get(start..start + size).ok_or_else(short)?);
                }
            }
        }
        Ok(())
    }

    /// Takes the meshes off nodes, removes those nodes and their parents that
    /// hold nothing any more, and drops what nothing uses.
    fn empty(&mut self, taken: &[usize]) -> Result<()> {
        if taken.is_empty() {
            return Ok(());
        }
        let pinned = self.pinned_nodes();
        let mut parents = vec![None; self.document.nodes.len()];
        for (parent, node) in self.document.nodes.iter().enumerate() {
            for child in &node.children {
                parents[child.get()] = Some(parent);
            }
        }
        let mut left: Vec<usize> = self
            .document
            .nodes
            .iter()
            .map(|node| node.children.len())
            .collect();
        let mut gone = BTreeSet::new();
        for index in taken {
            self.document.nodes[*index].mesh = None;
        }
        for index in taken {
            let mut next = Some(*index);
            while let Some(index) = next.take() {
                let node = &self.document.nodes[index];
                let holds = left[index] > 0
                    || pinned[index]
                    || node.mesh.is_some()
                    || node.camera.is_some()
                    || node.extras.is_some()
                    || !node.extensions.is_empty()
                    || !node.other.is_empty();
                if !holds && gone.insert(index) {
                    next = parents[index];
                    if let Some(parent) = next {
                        left[parent] -= 1;
                    }
                }
            }
        }
        let stays = |node: &Index<Node>| !gone.contains(&node.get());
        for node in &mut self.document.nodes {
            node.children.retain(stays);
        }
        for scene in &mut self.document.scenes {
            scene.nodes.retain(stays);
        }
        self.prune().map(drop)
    }
}

/// Sorts pieces along a curve that keeps neighbours together.
fn order_by_place(pieces: &mut [Piece]) {
    let (mut low, mut high) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for piece in pieces.iter() {
        for axis in 0..3 {
            low[axis] = low[axis].min(piece.center[axis]);
            high[axis] = high[axis].max(piece.center[axis]);
        }
    }
    let size = (0..3).map(|axis| high[axis] - low[axis]);
    let size = size.fold(f64::MIN_POSITIVE, f64::max);
    pieces.sort_by_cached_key(|piece| {
        let cell: [u64; 3] =
            std::array::from_fn(|axis| ((piece.center[axis] - low[axis]) / size * 1023.0) as u64);
        (0..10).fold(0u64, |code, bit| {
            (0..3).fold(code, |code, axis| {
                code | (cell[axis] >> bit & 1) << (3 * bit + axis as u64)
            })
        })
    });
}

const IDENTITY: [f64; 16] = [
    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
];

fn multiply(a: &[f64; 16], b: &[f64; 16]) -> [f64; 16] {
    std::array::from_fn(|i| (0..4).map(|k| a[k * 4 + i % 4] * b[i / 4 * 4 + k]).sum())
}

fn transform_point(m: &[f64; 16], [x, y, z]: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| m[i] * x + m[4 + i] * y + m[8 + i] * z + m[12 + i])
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn columns(m: &[f64; 16]) -> [[f64; 3]; 3] {
    [[m[0], m[1], m[2]], [m[4], m[5], m[6]], [m[8], m[9], m[10]]]
}

fn determinant(m: &[f64; 16]) -> f64 {
    let [x, y, z] = columns(m);
    dot(cross(x, y), z)
}

/// The matrix that turns normals: the inverse transpose, up to a positive factor.
fn cofactors(m: &[f64; 16]) -> [f64; 9] {
    let [x, y, z] = columns(m);
    let side = if determinant(m) < 0.0 { -1.0 } else { 1.0 };
    let rows = [cross(y, z), cross(z, x), cross(x, y)];
    std::array::from_fn(|i| rows[i / 3][i % 3] * side)
}

/// Turns a unit vector; one that a flat scale squashes to nothing stays.
fn direction(m: &[f64; 9], [x, y, z]: [f64; 3]) -> [f64; 3] {
    let turned: [f64; 3] = std::array::from_fn(|i| m[i] * x + m[3 + i] * y + m[6 + i] * z);
    let length = dot(turned, turned).sqrt();
    if length > 0.0 && length.is_finite() {
        turned.map(|value| value / length)
    } else {
        [x, y, z]
    }
}

struct Placement {
    translation: [f32; 3],
    rotation: [f32; 4],
    scale: [f32; 3],
}

/// Splits a transform without mirroring or shear.
fn decompose(m: &[f64; 16]) -> Option<Placement> {
    let axes = columns(m);
    let scale = axes.map(|axis| dot(axis, axis).sqrt());
    if determinant(m) <= 0.0 || scale.iter().any(|s| *s <= 1e-12) {
        return None;
    }
    let [x, y, z]: [[f64; 3]; 3] = std::array::from_fn(|i| axes[i].map(|v| v / scale[i]));
    if [dot(x, y), dot(y, z), dot(z, x)]
        .iter()
        .any(|cosine| cosine.abs() > 1e-5)
    {
        return None;
    }
    // The largest component first, so that nothing is divided by a small number.
    let squares = [
        1.0 + x[0] - y[1] - z[2],
        1.0 - x[0] + y[1] - z[2],
        1.0 - x[0] - y[1] + z[2],
        1.0 + x[0] + y[1] + z[2],
    ];
    let largest = (0..4).max_by(|a, b| squares[*a].total_cmp(&squares[*b]))?;
    let [a, b, c] = [y[2] - z[1], z[0] - x[2], x[1] - y[0]];
    let [d, e, f] = [x[1] + y[0], z[0] + x[2], y[2] + z[1]];
    let square = squares[largest];
    let quaternion = match largest {
        0 => [square, d, e, a],
        1 => [d, square, f, b],
        2 => [e, f, square, c],
        _ => [a, b, c, square],
    };
    let length = quaternion.iter().map(|v| v * v).sum::<f64>().sqrt();
    let placement = Placement {
        translation: [m[12], m[13], m[14]].map(|v| v as f32),
        rotation: quaternion.map(|v| (v / length) as f32),
        scale: scale.map(|v| {
            // Rounding would write scales nobody set.
            let near = v.round();
            if (v - near).abs() < 1e-6 && near > 0.0 {
                near as f32
            } else {
                v as f32
            }
        }),
    };
    Some(placement)
}
