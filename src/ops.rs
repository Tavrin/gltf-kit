//! Whole-file operations: removing what is unused or duplicated, merging.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use serde_json::Value;

use crate::accessor::{Budget, Format};
use crate::asset::Asset;
use crate::error::{Error, Result};
use crate::model::*;
use crate::refs::{nested_extensions, Kind, MESHOPT_EXTENSIONS};
use crate::uri::{is_data_uri, numbered, path_key};

/// How many objects of each kind an operation removed.
pub type Removed = BTreeMap<&'static str, usize>;

impl Asset {
    fn refuse_unknown_indices(&self) -> Result<()> {
        let unknown = self.document.unknown_index_extensions();
        if unknown.is_empty() {
            Ok(())
        } else {
            Err(Error::UnknownExtensions(unknown))
        }
    }

    /// Removes the objects no scene or animation uses, then the bytes nothing
    /// uses. Without scenes, everything reachable from any node is kept, and
    /// without nodes everything reachable from any mesh or material.
    ///
    /// Refuses files with unknown extensions that may hold indices; see
    /// [`Document::unknown_index_extensions`].
    pub fn prune(&mut self) -> Result<Removed> {
        self.refuse_unknown_indices()?;
        let mut parents = vec![None; self.document.nodes.len()];
        for (parent, node) in self.document.nodes.iter().enumerate() {
            for child in &node.children {
                if let Some(slot) = parents.get_mut(child.get()) {
                    *slot = Some(parent);
                }
            }
        }
        let mut live: BTreeMap<Kind, Vec<bool>> = Kind::CORE
            .iter()
            .map(|kind| (*kind, vec![false; self.document.count(*kind)]))
            .collect();
        let mut queue: Vec<(Kind, usize)> = Vec::new();
        let mut roots = |kind: Kind, count: usize| queue.extend((0..count).map(|i| (kind, i)));
        roots(Kind::Animation, self.document.animations.len());
        if !self.document.scenes.is_empty() {
            roots(Kind::Scene, self.document.scenes.len());
        } else if !self.document.nodes.is_empty() {
            roots(Kind::Node, self.document.nodes.len());
        } else {
            roots(Kind::Mesh, self.document.meshes.len());
            roots(Kind::Material, self.document.materials.len());
        }
        self.document.visit_refs_of(None, &mut |kind, index, _| {
            queue.push((kind, *index as usize))
        });
        while let Some((kind, index)) = queue.pop() {
            let Some(slot) = live.get_mut(&kind).and_then(|list| list.get_mut(index)) else {
                continue;
            };
            if std::mem::replace(slot, true) {
                continue;
            }
            // A joint outside every scene still gets its transform from its parents.
            if let (Kind::Node, Some(parent)) = (kind, parents.get(index).copied().flatten()) {
                queue.push((Kind::Node, parent));
            }
            self.document
                .visit_refs_of(Some((kind, index)), &mut |kind, index, _| {
                    queue.push((kind, *index as usize));
                });
        }
        // `compact` decides about views and buffers from what is left.
        live.remove(&Kind::BufferView);
        live.remove(&Kind::Buffer);
        let views = self.document.buffer_views.len();
        let mut removed = self.keep(&live);
        self.compact()?;
        let views = views - self.document.buffer_views.len();
        if views > 0 {
            removed.insert(Kind::BufferView.array(), views);
        }
        self.forget_unused_extensions();
        Ok(removed)
    }

    /// Keeps the objects marked `true` and rewrites every index.
    fn keep(&mut self, live: &BTreeMap<Kind, Vec<bool>>) -> Removed {
        fn filter<T>(items: &mut Vec<T>, live: &[bool]) {
            let mut flags = live.iter();
            items.retain(|_| flags.next().copied().unwrap_or(true));
        }
        let mut removed = Removed::new();
        let mut maps: BTreeMap<Kind, Vec<u32>> = BTreeMap::new();
        for (kind, flags) in live {
            let dead = flags.iter().filter(|flag| !**flag).count();
            if dead == 0 {
                continue;
            }
            removed.insert(kind.array(), dead);
            let mut next = 0;
            let map = flags
                .iter()
                .map(|flag| {
                    let index = next;
                    next += u32::from(*flag);
                    index
                })
                .collect();
            maps.insert(*kind, map);
            let document = &mut self.document;
            match kind {
                Kind::Scene => filter(&mut document.scenes, flags),
                Kind::Node => filter(&mut document.nodes, flags),
                Kind::Mesh => filter(&mut document.meshes, flags),
                Kind::Material => filter(&mut document.materials, flags),
                Kind::Texture => filter(&mut document.textures, flags),
                Kind::Image => filter(&mut document.images, flags),
                Kind::Sampler => filter(&mut document.samplers, flags),
                Kind::Skin => filter(&mut document.skins, flags),
                Kind::Animation => filter(&mut document.animations, flags),
                Kind::Camera => filter(&mut document.cameras, flags),
                Kind::Accessor => filter(&mut document.accessors, flags),
                Kind::BufferView => filter(&mut document.buffer_views, flags),
                Kind::Buffer => {
                    filter(&mut document.buffers, flags);
                    filter(&mut self.buffers, flags);
                }
                _ => {}
            }
        }
        if !maps.is_empty() {
            self.document.visit_refs(&mut |kind, index, _| {
                if let Some(new) = maps.get(&kind).and_then(|map| map.get(*index as usize)) {
                    *index = *new;
                }
            });
        }
        let images = self.document.images.iter();
        let named: HashSet<&str> = images.filter_map(|image| image.uri.as_deref()).collect();
        self.files.retain(|uri, _| named.contains(uri.as_str()));
        removed
    }

    /// Drops buffer bytes that no buffer view covers, and buffer views and
    /// buffers that nothing uses. When the file has unknown extensions that
    /// may point at buffer views, every view is kept; when they name buffers
    /// themselves, nothing changes.
    pub fn compact(&mut self) -> Result<()> {
        if self.buffers.len() != self.document.buffers.len() {
            return Err(Error::Invalid(
                "the asset has no data for some buffers".into(),
            ));
        }
        if !self.document.unknown_buffer_extensions().is_empty() {
            return Ok(());
        }
        let renumber = self.document.unknown_index_extensions().is_empty();
        if renumber {
            let mut views = vec![false; self.document.buffer_views.len()];
            self.document.visit_refs(&mut |kind, index, _| {
                if kind == Kind::BufferView {
                    if let Some(flag) = views.get_mut(*index as usize) {
                        *flag = true;
                    }
                }
            });
            self.keep(&BTreeMap::from([(Kind::BufferView, views)]));
            let mut buffers = vec![false; self.document.buffers.len()];
            self.document.visit_refs(&mut |kind, index, _| {
                if kind == Kind::Buffer {
                    if let Some(flag) = buffers.get_mut(*index as usize) {
                        *flag = true;
                    }
                }
            });
            self.keep(&BTreeMap::from([(Kind::Buffer, buffers)]));
        }

        // The ranges in use, per buffer: views, and the sources of compressed views.
        let placeholder: Vec<bool> = (0..self.buffers.len())
            .map(|index| self.has_no_data(index))
            .collect();
        let mut ranges: Vec<Vec<(u64, u64)>> = vec![Vec::new(); self.buffers.len()];
        let mut note = |buffer: usize, offset: u64, length: u64| -> Result<()> {
            let data = self.buffers.get(buffer).map_or(0, |data| data.len() as u64);
            if placeholder.get(buffer) == Some(&true) {
                return Ok(());
            }
            match offset.checked_add(length) {
                Some(end) if end <= data => {
                    ranges[buffer].push((offset, end));
                    Ok(())
                }
                _ => Err(Error::Invalid(format!(
                    "a buffer view exceeds buffer {buffer}"
                ))),
            }
        };
        for view in &self.document.buffer_views {
            note(
                view.buffer.get(),
                view.byte_offset.unwrap_or(0),
                view.byte_length,
            )?;
            for name in MESHOPT_EXTENSIONS {
                if let Some(payload) = view.extensions.get(name) {
                    let field = |key: &str| payload.get(key).and_then(Value::as_u64);
                    if let (Some(buffer), Some(length)) = (field("buffer"), field("byteLength")) {
                        note(buffer as usize, field("byteOffset").unwrap_or(0), length)?;
                    }
                }
            }
        }
        // Merge overlapping ranges, so views that share bytes keep sharing them.
        let mut moves: Vec<Vec<(u64, u64, u64)>> = Vec::with_capacity(ranges.len());
        for (index, mut list) in ranges.into_iter().enumerate() {
            list.sort_unstable();
            let mut merged: Vec<(u64, u64)> = Vec::new();
            for (start, end) in list {
                match merged.last_mut() {
                    Some((_, last)) if start < *last => *last = end.max(*last),
                    _ => merged.push((start, end)),
                }
            }
            if placeholder[index] {
                moves.push(Vec::new());
                continue;
            }
            let old = &self.buffers[index];
            let mut new = Vec::new();
            let mut table = Vec::with_capacity(merged.len());
            for (start, end) in merged {
                // Keep the alignment the data had.
                while new.len() as u64 % 4 != start % 4 {
                    new.push(0);
                }
                table.push((start, end, new.len() as u64));
                new.extend_from_slice(&old[start as usize..end as usize]);
            }
            self.document.buffers[index].byte_length = new.len() as u64;
            self.buffers[index] = new;
            moves.push(table);
        }
        let relocate = |buffer: usize, offset: u64| -> u64 {
            let Some(table) = moves.get(buffer) else {
                return offset;
            };
            let after = table.partition_point(|(start, ..)| *start <= offset);
            match after.checked_sub(1).and_then(|at| table.get(at)) {
                Some((start, _, new)) => new + (offset - start),
                None => offset,
            }
        };
        for view in &mut self.document.buffer_views {
            let old = view.byte_offset.unwrap_or(0);
            let new = relocate(view.buffer.get(), old);
            if new != old {
                view.byte_offset = Some(new);
            }
            for name in MESHOPT_EXTENSIONS {
                if let Some(payload) = view.extensions.get_mut(name) {
                    let offset = payload
                        .get("byteOffset")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    if let Some(buffer) = payload.get("buffer").and_then(Value::as_u64) {
                        payload["byteOffset"] = relocate(buffer as usize, offset).into();
                    }
                }
            }
        }
        Ok(())
    }

    /// Removes extension names from `extensionsUsed` and `extensionsRequired`
    /// when nothing in the file carries them any more. Extensions that have
    /// no payload by design are left alone.
    pub fn forget_unused_extensions(&mut self) {
        const WITHOUT_PAYLOAD: [&str; 2] = ["KHR_mesh_quantization", "KHR_texture_float"];
        let mut present = BTreeSet::new();
        self.document.visit_extensions(&mut |extensions, _| {
            nested_extensions(extensions, &mut |name, _| {
                present.insert(name.to_owned());
            });
        });
        let known = |name: &String| {
            WITHOUT_PAYLOAD.contains(&name.as_str())
                || present.contains(name)
                || !crate::refs::KNOWN_EXTENSIONS.contains(&name.as_str())
        };
        self.document.extensions_used.retain(known);
        self.document.extensions_required.retain(known);
    }

    /// Merges identical accessors, images, samplers, textures, materials and
    /// meshes. Materials and meshes with different names stay separate,
    /// because engines bind to those names, and so do those an animation
    /// changes through `KHR_animation_pointer`.
    pub fn dedup(&mut self) -> Result<Removed> {
        self.refuse_unknown_indices()?;
        if self.is_compressed() {
            return Err(Error::Unsupported(
                "decompress the asset before removing duplicates".into(),
            ));
        }
        let mut removed = Removed::new();
        for kind in [
            Kind::Accessor,
            Kind::Image,
            Kind::Sampler,
            Kind::Texture,
            Kind::Material,
            Kind::Mesh,
        ] {
            let mut animated = BTreeSet::new();
            self.document.visit_refs(&mut |target, index, pointer| {
                if target == kind && pointer.ends_with("/KHR_animation_pointer/pointer") {
                    animated.insert(*index as usize);
                }
            });
            let document = &self.document;
            let map = match kind {
                Kind::Accessor => self.duplicate_accessors()?,
                Kind::Image => self.duplicate_images()?,
                Kind::Sampler => duplicates(&document.samplers, &animated, |s| s.name = None)?,
                Kind::Texture => duplicates(&document.textures, &animated, |t| t.name = None)?,
                Kind::Material => duplicates(&document.materials, &animated, |_| {})?,
                _ => duplicates(&document.meshes, &animated, |_| {})?,
            };
            let live: Vec<bool> = map
                .iter()
                .enumerate()
                .map(|(index, first)| index == *first)
                .collect();
            if live.iter().all(|flag| *flag) {
                continue;
            }
            self.document.visit_refs(&mut |target, index, _| {
                if target == kind {
                    if let Some(first) = map.get(*index as usize) {
                        *index = *first as u32;
                    }
                }
            });
            removed.append(&mut self.keep(&BTreeMap::from([(kind, live)])));
        }
        self.compact()?;
        Ok(removed)
    }

    fn duplicate_accessors(&self) -> Result<Vec<usize>> {
        // A buffer view cannot serve as both indices and attributes.
        let mut role = vec![0u8; self.document.accessors.len()];
        for primitive in self
            .document
            .meshes
            .iter()
            .flat_map(|mesh| &mesh.primitives)
        {
            let attributes = primitive.attributes.values();
            for accessor in attributes.chain(primitive.targets.iter().flat_map(|t| t.values())) {
                if let Some(role) = role.get_mut(accessor.get()) {
                    *role |= 1;
                }
            }
            if let Some(role) = primitive.indices.and_then(|i| role.get_mut(i.get())) {
                *role |= 2;
            }
        }
        type Key = (Format, u8, bool, bool);
        let mut seen: HashMap<(Key, u64), Vec<usize>> = HashMap::new();
        let mut map = Vec::with_capacity(self.document.accessors.len());
        let mut budget = Budget::new(self);
        for (index, accessor) in self.document.accessors.iter().enumerate() {
            let id = Index::new(index as u32);
            let data = self.packed(id)?;
            budget.spend(data.len())?;
            let mut hasher = DefaultHasher::new();
            data.hash(&mut hasher);
            serde_json::to_string(&(&accessor.extensions, &accessor.extras))?.hash(&mut hasher);
            let key = (
                self.format(id)?,
                role[index],
                accessor.min.is_empty(),
                accessor.sparse.is_some(),
            );
            let candidates = seen.entry((key, hasher.finish())).or_default();
            let mut first = index;
            for candidate in candidates.iter() {
                let other = &self.document.accessors[*candidate];
                if other.extensions == accessor.extensions
                    && other.extras == accessor.extras
                    && self.packed(Index::new(*candidate as u32))? == data
                {
                    first = *candidate;
                    break;
                }
            }
            if first == index {
                candidates.push(index);
            }
            map.push(first);
        }
        Ok(map)
    }

    fn duplicate_images(&self) -> Result<Vec<usize>> {
        // The first image with the same data, by file or view, so that data
        // many images share is read once.
        let mut contents: HashMap<_, usize> = HashMap::new();
        let mut hashes: HashMap<u64, Vec<usize>> = HashMap::new();
        let mut seen: HashMap<(usize, String), usize> = HashMap::new();
        let mut map = Vec::with_capacity(self.document.images.len());
        let mut budget = Budget::new(self);
        for (index, image) in self.document.images.iter().enumerate() {
            let source = (image.uri.as_deref(), image.buffer_view);
            let content = match contents.get(&source) {
                Some(content) => *content,
                None => {
                    let Ok(data) = self.image_bytes(Index::new(index as u32)) else {
                        map.push(index);
                        continue;
                    };
                    budget.spend(data.len())?;
                    let mut hasher = DefaultHasher::new();
                    data.hash(&mut hasher);
                    let candidates = hashes.entry(hasher.finish()).or_default();
                    let same = candidates.iter().copied().find(|candidate| {
                        self.image_bytes(Index::new(*candidate as u32))
                            .is_ok_and(|bytes| bytes == data)
                    });
                    if same.is_none() {
                        candidates.push(index);
                    }
                    let content = same.unwrap_or(index);
                    contents.insert(source, content);
                    content
                }
            };
            let rest = serde_json::to_string(&(&image.extensions, &image.extras))?;
            map.push(*seen.entry((content, rest)).or_insert(index));
        }
        Ok(map)
    }

    /// Appends the content of `other`, whose scenes become additional scenes.
    /// Copyright notices are joined. Returns the indices of the added scenes.
    ///
    /// Refuses when `other` has unknown extensions that may hold indices, and
    /// when an index of `self` points at nothing: it would point at an object
    /// of `other` afterwards.
    pub fn merge(&mut self, mut other: Self) -> Result<Vec<Index<Scene>>> {
        other.refuse_unknown_indices()?;
        if let Some(pointer) = self.document.dangling_index() {
            return Err(Error::Missing(format!("the object {pointer} refers to")));
        }
        if self.buffers.len() != self.document.buffers.len()
            || other.buffers.len() != other.document.buffers.len()
        {
            return Err(Error::Invalid(
                "an asset has no data for some buffers".into(),
            ));
        }
        for (name, payload) in &other.document.extensions {
            let nested = Kind::NESTED.iter().any(|(_, known, _)| known == name);
            if let Some(mine) = self.document.extensions.get(name) {
                if !nested && mine != payload {
                    return Err(Error::Unsupported(format!(
                        "both files have a different {name} at their root"
                    )));
                }
            }
        }
        let shift: BTreeMap<Kind, u32> = Kind::CORE
            .into_iter()
            .chain(Kind::NESTED.iter().map(|(kind, ..)| *kind))
            .map(|kind| (kind, self.document.count(kind) as u32))
            .collect();
        other.document.visit_refs(&mut |kind, index, _| {
            *index = index.saturating_add(shift.get(&kind).copied().unwrap_or(0));
        });

        // External files: same path, other content. `None` stands for a file
        // that could not be read, which must not be mistaken for another one.
        let mut mine: HashMap<String, Option<String>> = HashMap::new();
        mine.extend(self.missing_files.keys().map(|uri| (path_key(uri), None)));
        let files = self.files.keys();
        mine.extend(files.map(|uri| (path_key(uri), Some(uri.clone()))));
        let mut taken: HashSet<String> = HashSet::new();
        let path_of = |buffer: &Buffer| {
            let uri = buffer.uri.as_deref().filter(|uri| !is_data_uri(uri));
            uri.map(path_key)
        };
        taken.extend(self.document.buffers.iter().filter_map(path_of));
        for buffer in &mut other.document.buffers {
            if path_of(buffer).is_some_and(|path| taken.contains(&path) || mine.contains_key(&path))
            {
                buffer.uri = None;
            }
        }
        taken.extend(other.document.buffers.iter().filter_map(path_of));
        let theirs = other.files.keys().chain(other.missing_files.keys());
        taken.extend(theirs.map(|uri| path_key(uri)));
        let mut renamed: HashMap<String, String> = HashMap::new();
        let files = std::mem::take(&mut other.files).into_iter();
        let missing = std::mem::take(&mut other.missing_files).into_iter();
        for (uri, content) in files
            .map(|(uri, bytes)| (uri, Ok(bytes)))
            .chain(missing.map(|(uri, reason)| (uri, Err(reason))))
        {
            let mut name = uri.clone();
            let mut attempt = 0;
            loop {
                let path = path_key(&name);
                let usable = match (mine.get(&path), &content) {
                    (None, _) => attempt == 0 || taken.insert(path),
                    (Some(None), content) => content.is_err(),
                    (Some(Some(mine)), Ok(bytes)) => self.files.get(mine) == Some(bytes),
                    (Some(Some(_)), Err(_)) => false,
                };
                if usable {
                    break;
                }
                attempt += 1;
                name = numbered(&uri, attempt);
            }
            match content {
                Ok(bytes) => {
                    self.files.insert(name.clone(), bytes);
                }
                Err(reason) => {
                    self.missing_files.insert(name.clone(), reason);
                }
            }
            if name != uri {
                renamed.insert(uri, name);
            }
        }
        for image in &mut other.document.images {
            if let Some(name) = image.uri.as_ref().and_then(|uri| renamed.get(uri)) {
                image.uri = Some(name.clone());
            }
        }

        let theirs = other.document;
        let mine = &mut self.document;
        let first_scene = mine.scenes.len() as u32;
        let added = theirs.scenes.len() as u32;
        if mine.scene.is_none() {
            mine.scene = theirs.scene;
        }
        mine.scenes.extend(theirs.scenes);
        mine.nodes.extend(theirs.nodes);
        mine.meshes.extend(theirs.meshes);
        mine.materials.extend(theirs.materials);
        mine.textures.extend(theirs.textures);
        mine.images.extend(theirs.images);
        mine.samplers.extend(theirs.samplers);
        mine.skins.extend(theirs.skins);
        mine.animations.extend(theirs.animations);
        mine.cameras.extend(theirs.cameras);
        mine.accessors.extend(theirs.accessors);
        mine.buffer_views.extend(theirs.buffer_views);
        mine.buffers.extend(theirs.buffers);
        self.buffers.append(&mut other.buffers);
        // What a file requires it must also use, even if it does not say so.
        let required = theirs.extensions_required.iter();
        let used: Vec<String> = theirs
            .extensions_used
            .iter()
            .chain(required)
            .cloned()
            .collect();
        for (list, names) in [
            (&mut mine.extensions_used, used),
            (&mut mine.extensions_required, theirs.extensions_required),
        ] {
            let mut known: HashSet<String> = list.iter().cloned().collect();
            list.extend(names.into_iter().filter(|name| known.insert(name.clone())));
        }
        for (name, payload) in theirs.extensions {
            match mine.extensions.get_mut(&name) {
                None => {
                    mine.extensions.insert(name, payload);
                }
                Some(existing) => {
                    let array = Kind::NESTED
                        .iter()
                        .find(|(_, known, _)| *known == name)
                        .map(|(_, _, array)| *array);
                    let Some(array) = array else { continue };
                    let extra = payload.get(array).and_then(Value::as_array).cloned();
                    let extra = extra.unwrap_or_default();
                    match existing.get_mut(array) {
                        Some(Value::Array(items)) => items.extend(extra),
                        _ => match existing {
                            Value::Object(fields) => {
                                fields.insert(array.to_owned(), extra.into());
                            }
                            other => *other = payload,
                        },
                    }
                }
            }
        }
        match (&mut mine.asset.copyright, theirs.asset.copyright) {
            (Some(mine), Some(theirs)) if !mine.contains(&theirs) => {
                mine.push_str("; ");
                mine.push_str(&theirs);
            }
            (slot @ None, theirs) => *slot = theirs,
            _ => {}
        }
        Ok((first_scene..first_scene + added).map(Index::new).collect())
    }

    /// Moves the nodes of every scene into the first one and drops the others.
    pub fn join_scenes(&mut self) {
        let mut nodes = Vec::new();
        let mut seen = HashSet::new();
        for scene in &self.document.scenes {
            for node in &scene.nodes {
                if seen.insert(*node) {
                    nodes.push(*node);
                }
            }
        }
        if let Some(first) = self.document.scenes.first_mut() {
            first.nodes = nodes;
            self.document.scenes.truncate(1);
            self.document.scene = Some(Index::new(0));
        }
    }

    /// Stores morph targets as sparse accessors where that is smaller: most
    /// facial shapes move a small part of the vertices. Returns the bytes saved.
    pub fn sparsify_morphs(&mut self) -> Result<u64> {
        let mut targets = BTreeSet::new();
        for primitive in self
            .document
            .meshes
            .iter()
            .flat_map(|mesh| &mesh.primitives)
        {
            targets.extend(primitive.targets.iter().flat_map(|t| t.values().copied()));
        }
        let mut saved = 0;
        let mut budget = Budget::new(self);
        for index in targets {
            let accessor = self.document.get(index)?;
            if accessor.sparse.is_some() || accessor.buffer_view.is_none() {
                continue;
            }
            let format = self.format(index)?;
            let size = format.size();
            let packed = self.packed(index)?;
            budget.spend(packed.len())?;
            let moved: Vec<u32> = packed
                .chunks_exact(size)
                .enumerate()
                // Negative zero is not a movement either.
                .filter(|(_, element)| {
                    if format.component == Component::F32 {
                        element
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .any(|bytes| f32::from_le_bytes(*bytes) != 0.0)
                    } else {
                        element.iter().any(|byte| *byte != 0)
                    }
                })
                .map(|(position, _)| position as u32)
                .collect();
            let small = moved.last().is_none_or(|last| *last < 65536);
            let index_size = if small { 2 } else { 4 };
            let sparse_size = (moved.len() * (size + index_size)).next_multiple_of(4);
            // A buffer view costs about 200 bytes of JSON.
            if sparse_size + 400 >= packed.len() {
                continue;
            }
            saved += (packed.len() - sparse_size) as u64;
            let sparse = if moved.is_empty() {
                None
            } else {
                let mut values = Vec::with_capacity(moved.len() * size);
                for position in &moved {
                    values.extend_from_slice(&packed[*position as usize * size..][..size]);
                }
                let mut indices = Vec::with_capacity(moved.len() * index_size);
                for position in &moved {
                    indices.extend_from_slice(&position.to_le_bytes()[..index_size]);
                }
                drop(packed);
                Some(Sparse {
                    count: moved.len() as u64,
                    indices: SparseIndices {
                        buffer_view: self.add_view(&indices, None, None),
                        component_type: if small {
                            Component::U16
                        } else {
                            Component::U32
                        }
                        .gl(),
                        ..SparseIndices::default()
                    },
                    values: SparseValues {
                        buffer_view: self.add_view(&values, None, None),
                        ..SparseValues::default()
                    },
                    ..Sparse::default()
                })
            };
            let accessor = &mut self.document[index];
            accessor.buffer_view = None;
            accessor.byte_offset = None;
            accessor.sparse = sparse;
        }
        self.compact()?;
        Ok(saved)
    }
}

/// For each item the position of the first equal one, after `normalize`
/// removes what does not matter for equality. Items in `apart` stay alone.
fn duplicates<T: serde::Serialize + Clone>(
    items: &[T],
    apart: &BTreeSet<usize>,
    normalize: impl Fn(&mut T),
) -> Result<Vec<usize>> {
    let mut seen = HashMap::new();
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            if apart.contains(&index) {
                return Ok(index);
            }
            let mut item = item.clone();
            normalize(&mut item);
            Ok(*seen.entry(serde_json::to_string(&item)?).or_insert(index))
        })
        .collect()
}
