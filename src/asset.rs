//! Loading and saving: `.gltf`, `.glb`, buffers and external files.

use std::collections::{BTreeSet, HashMap};
use std::path::{Component as PathPart, Path, PathBuf};

use indexmap::IndexMap;

use crate::accessor::Budget;
use crate::error::{invalid, Error, Result};
use crate::model::*;
use crate::refs::MESHOPT_EXTENSIONS;
use crate::uri::{
    decode_data_uri, encode_data_uri, is_data_uri, numbered, path_key, percent_decode,
    percent_encode,
};

const GLB_MAGIC: u32 = 0x4654_6c67;
const CHUNK_JSON: u32 = 0x4e4f_534a;
const CHUNK_BIN: u32 = 0x004e_4942;

/// Upper bounds on what a file may make this crate allocate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    /// Bytes read from one external file or data URI (default 4 GiB).
    pub max_file_bytes: u64,
    /// Bytes produced by one [`Asset::decompress`] or accessor read (default
    /// 2 GiB). Operations over all accessors share one such limit, or four
    /// times the size of the buffers when that is more, and buffers and
    /// images that repeat the file of an earlier one may add as much.
    pub max_decoded_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_file_bytes: 4 << 30,
            max_decoded_bytes: 2_147_483_647,
        }
    }
}

/// Reads the external files a `.gltf` names.
pub trait Resolver {
    /// The bytes behind `uri`, which is as written in the file (still
    /// percent-encoded, never a data URI).
    fn read(&self, uri: &str, limits: &Limits) -> Result<Vec<u8>>;
}

/// Refuses every external file: for self-contained files from anywhere.
pub struct NoFiles;

impl Resolver for NoFiles {
    fn read(&self, uri: &str, _: &Limits) -> Result<Vec<u8>> {
        Err(Error::Uri(
            uri.to_owned(),
            "external files are disabled".into(),
        ))
    }
}

/// Reads files relative to a directory, and nothing outside it.
///
/// Absolute paths, URLs and `..` that leaves the root are refused, so a
/// hostile file cannot pull other files of the machine into an output.
/// Symbolic links are followed, so do not unpack untrusted archives that
/// contain links into the directory.
pub struct Directory {
    base: PathBuf,
    root: PathBuf,
}

impl Directory {
    /// Reads below `base`, the directory of the `.gltf` file.
    pub fn new(base: impl Into<PathBuf>) -> Self {
        let base = base.into();
        Self {
            root: base.clone(),
            base,
        }
    }

    /// Lets `..` climb up to `root`, for exports that keep textures beside
    /// the model directory. `root` must be a parent of the base directory.
    pub fn with_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.root = root.into();
        self
    }

    fn resolve(&self, uri: &str) -> Result<PathBuf> {
        let refuse = |reason: &str| Error::Uri(uri.to_owned(), reason.to_owned());
        let path = percent_decode(uri).ok_or_else(|| refuse("invalid percent escape"))?;
        let path = path.replace('\\', "/");
        let scheme = path.split(['/', '?', '#']).next().unwrap_or_default();
        if scheme.contains(':') {
            return Err(refuse("not a relative path"));
        }
        if path.contains('\0') {
            return Err(refuse("contains a NUL byte"));
        }
        // `..` in the directories themselves cannot be compared as text.
        let climbs = |path: &Path| path.components().any(|part| part == PathPart::ParentDir);
        let climbs = climbs(&self.base) || climbs(&self.root);
        let absolute = |path: &Path| {
            // The parent of a bare file name is the empty path.
            let path = if path.as_os_str().is_empty() {
                Path::new(".")
            } else {
                path
            };
            if climbs {
                std::fs::canonicalize(path)
            } else {
                std::path::absolute(path)
            }
        };
        let mut full = absolute(&self.base).map_err(|_| refuse("invalid base"))?;
        let root = absolute(&self.root).map_err(|_| refuse("invalid root"))?;
        for part in Path::new(&path).components() {
            match part {
                PathPart::Normal(name) => full.push(name),
                PathPart::CurDir => {}
                PathPart::ParentDir => {
                    full.pop();
                }
                PathPart::RootDir | PathPart::Prefix(_) => {
                    return Err(refuse("not a relative path"));
                }
            }
        }
        if !full.starts_with(&root) {
            return Err(refuse("outside the directory of the file"));
        }
        Ok(full)
    }
}

impl Resolver for Directory {
    fn read(&self, uri: &str, limits: &Limits) -> Result<Vec<u8>> {
        let path = self.resolve(uri)?;
        read_file(&path, limits)
    }
}

fn read_file(path: &Path, limits: &Limits) -> Result<Vec<u8>> {
    use std::io::Read as _;
    let failed = |error| Error::Io(path.display().to_string(), error);
    let file = std::fs::File::open(path).map_err(failed)?;
    if file.metadata().map_err(failed)?.is_dir() {
        return Err(Error::Uri(
            path.display().to_string(),
            "is a directory".into(),
        ));
    }
    let mut bytes = Vec::new();
    file.take(limits.max_file_bytes.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    if bytes.len() as u64 > limits.max_file_bytes {
        return Err(Error::Limit(format!(
            "{} is larger than {} bytes",
            path.display(),
            limits.max_file_bytes
        )));
    }
    Ok(bytes)
}

/// A glTF document with its binary data.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Asset {
    /// The JSON document.
    pub document: Document,
    /// The data of each buffer of the document. Empty for the placeholder
    /// buffers of meshopt compression, which have no data.
    pub buffers: Vec<Vec<u8>>,
    /// External image files by URI, as written in the document.
    pub files: IndexMap<String, Vec<u8>>,
    /// External images that could not be read, with the reason. They do not
    /// fail the load; [`Asset::validate`] reports them.
    pub missing_files: IndexMap<String, String>,
    /// GLB chunks other than JSON and BIN, kept as read.
    pub extra_chunks: Vec<(u32, Vec<u8>)>,
    /// Limits applied to later reads and decodes.
    pub limits: Limits,
}

/// A `.gltf` and the files that go with it.
#[derive(Debug, Clone, PartialEq)]
pub struct Files {
    /// The `.gltf` JSON.
    pub json: Vec<u8>,
    /// Other files: relative path (decoded, not a URI) and content.
    pub files: Vec<(String, Vec<u8>)>,
}

/// Bounds the copies of files that a document names more than once, possibly
/// with other spellings of the path.
struct Repeats {
    sizes: HashMap<String, usize>,
    left: usize,
}

impl Repeats {
    fn allow(&mut self, uri: &str) -> Result<()> {
        let size = self.sizes.get(&path_key(uri)).copied().unwrap_or(0);
        let left = self.left.checked_sub(size);
        self.left =
            left.ok_or_else(|| Error::Limit(format!("{} is used too often", shorten(uri))))?;
        Ok(())
    }

    fn note(&mut self, uri: &str, size: usize) {
        self.sizes.insert(path_key(uri), size);
    }
}

/// Whether a buffer is marked as the place decompressed data would go.
fn is_fallback(buffer: &Buffer) -> bool {
    MESHOPT_EXTENSIONS.iter().any(|name| {
        let flag = buffer.extensions.get(*name).map(|e| e.get("fallback"));
        flag == Some(Some(&serde_json::Value::Bool(true)))
    })
}

/// Which buffers only mark where decompressed data would go.
pub(crate) fn placeholders(document: &Document) -> Vec<bool> {
    // The flag is optional: a buffer without a URI that only holds the
    // destination of compressed views, and no compressed data, has no data.
    let count = document.buffers.len();
    let (mut destination, mut data) = (vec![false; count], vec![false; count]);
    let mark = |list: &mut Vec<bool>, index: Option<usize>| {
        if let Some(flag) = index.and_then(|index| list.get_mut(index)) {
            *flag = true;
        }
    };
    for view in &document.buffer_views {
        let mut compressed = false;
        for payload in MESHOPT_EXTENSIONS
            .iter()
            .filter_map(|name| view.extensions.get(*name))
        {
            compressed = true;
            let source = payload.get("buffer").and_then(serde_json::Value::as_u64);
            mark(&mut data, source.and_then(|s| usize::try_from(s).ok()));
        }
        let list = if compressed {
            &mut destination
        } else {
            &mut data
        };
        mark(list, Some(view.buffer.get()));
    }
    let buffers = document.buffers.iter().enumerate();
    buffers
        .map(|(index, buffer)| {
            is_fallback(buffer) || buffer.uri.is_none() && destination[index] && !data[index]
        })
        .collect()
}

impl Asset {
    /// Reads a `.gltf` or `.glb` file and everything it refers to.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let base = path.parent().unwrap_or(Path::new(""));
        Self::open_with(path, &Directory::new(base), Limits::default())
    }

    /// [`Asset::open`] with a chosen resolver and limits.
    pub fn open_with(path: impl AsRef<Path>, files: &dyn Resolver, limits: Limits) -> Result<Self> {
        let bytes = read_file(path.as_ref(), &limits)?;
        Self::from_slice_with(&bytes, files, limits)
    }

    /// Reads a self-contained `.glb` or `.gltf`; external files are refused.
    pub fn from_slice(bytes: &[u8]) -> Result<Self> {
        Self::from_slice_with(bytes, &NoFiles, Limits::default())
    }

    /// Reads a `.glb` or `.gltf` from memory.
    pub fn from_slice_with(bytes: &[u8], files: &dyn Resolver, limits: Limits) -> Result<Self> {
        let glb = if bytes.starts_with(b"glTF") {
            Some(parse_glb(bytes)?)
        } else {
            None
        };
        let document: Document = serde_json::from_slice(json_of(bytes)?)?;

        let mut asset = Self {
            document,
            limits,
            ..Self::default()
        };
        let mut chunk = None;
        if let Some(glb) = glb {
            chunk = glb.bin;
            asset.extra_chunks = glb
                .extra
                .into_iter()
                .map(|(kind, data)| (kind, data.to_vec()))
                .collect();
        }
        let mut repeats = Repeats {
            sizes: HashMap::new(),
            left: asset.limits.max_decoded_bytes,
        };
        for index in 0..asset.document.buffers.len() {
            let buffer = &asset.document.buffers[index];
            let length = buffer.byte_length;
            let bytes = match &buffer.uri {
                None if index == 0 && chunk.is_some() => {
                    // The chunk is padded to four bytes; the buffer is not.
                    let chunk = chunk.unwrap_or_default();
                    let used = usize::try_from(length)
                        .unwrap_or(usize::MAX)
                        .min(chunk.len());
                    let padding_only = chunk.len() - used < 4;
                    chunk[..if padding_only { used } else { chunk.len() }].to_vec()
                }
                // Legal but unusable: whatever reads it gets an error.
                None => {
                    asset.buffers.push(Vec::new());
                    continue;
                }
                Some(_) if is_fallback(buffer) => {
                    asset.buffers.push(Vec::new());
                    continue;
                }
                Some(uri) if is_data_uri(uri) => asset.read_uri(uri, files)?,
                Some(uri) => {
                    repeats.allow(uri)?;
                    let bytes = asset.read_uri(uri, files)?;
                    repeats.note(uri, bytes.len());
                    bytes
                }
            };
            if (bytes.len() as u64) < length {
                return Err(invalid(format!(
                    "buffer {index} declares {length} bytes but has {}",
                    bytes.len()
                )));
            }
            asset.buffers.push(bytes);
        }
        for image in &asset.document.images {
            let Some(uri) = &image.uri else { continue };
            if is_data_uri(uri) || asset.files.contains_key(uri) {
                continue;
            }
            repeats.allow(uri)?;
            match files.read(uri, &asset.limits) {
                Ok(bytes) => {
                    repeats.note(uri, bytes.len());
                    asset.files.insert(uri.clone(), bytes);
                }
                Err(error) => {
                    asset.missing_files.insert(uri.clone(), error.to_string());
                }
            }
        }
        Ok(asset)
    }

    fn read_uri(&self, uri: &str, files: &dyn Resolver) -> Result<Vec<u8>> {
        match decode_data_uri(uri) {
            Some(decoded) => decoded
                .map(|(_, bytes)| bytes)
                .map_err(|reason| Error::Uri(shorten(uri), reason.to_owned())),
            None => files.read(uri, &self.limits),
        }
    }

    /// The encoded bytes of an image (PNG, JPEG, KTX2, ...), wherever they are.
    pub fn image_bytes(&self, index: Index<Image>) -> Result<std::borrow::Cow<'_, [u8]>> {
        use std::borrow::Cow;
        let image = self.document.get(index)?;
        if let Some(view) = image.buffer_view {
            return self.view_bytes(view).map(Cow::Borrowed);
        }
        let Some(uri) = &image.uri else {
            return Err(invalid(format!(
                "image {} has neither a URI nor a buffer view",
                index.raw()
            )));
        };
        if let Some(decoded) = decode_data_uri(uri) {
            return decoded
                .map(|(_, bytes)| Cow::Owned(bytes))
                .map_err(|reason| Error::Uri(shorten(uri), reason.to_owned()));
        }
        self.files
            .get(uri)
            .map(|bytes| Cow::Borrowed(bytes.as_slice()))
            .ok_or_else(|| {
                let reason = self.missing_files.get(uri);
                Error::Uri(
                    uri.clone(),
                    reason.cloned().unwrap_or_else(|| "not loaded".into()),
                )
            })
    }

    /// Replaces the bytes of an image and stores them in a buffer view.
    pub fn set_image(&mut self, index: Index<Image>, mime_type: &str, bytes: &[u8]) -> Result<()> {
        self.document.get(index)?;
        let view = self.add_view(bytes, None, None);
        let image = &mut self.document[index];
        image.uri = None;
        image.mime_type = Some(mime_type.to_owned());
        image.buffer_view = Some(view);
        Ok(())
    }

    /// The bytes of a buffer view. Compressed views must be decompressed first.
    pub fn view_bytes(&self, index: Index<BufferView>) -> Result<&[u8]> {
        let view = self.document.get(index)?;
        self.range(view.buffer, view.byte_offset, view.byte_length)
            .ok_or_else(|| {
                if MESHOPT_EXTENSIONS
                    .iter()
                    .any(|name| view.extensions.contains_key(*name))
                {
                    Error::Unsupported(format!(
                        "buffer view {} is meshopt-compressed; call decompress first",
                        index.raw()
                    ))
                } else {
                    invalid(format!("buffer view {} exceeds its buffer", index.raw()))
                }
            })
    }

    pub(crate) fn range(
        &self,
        buffer: Index<Buffer>,
        offset: Option<u64>,
        length: u64,
    ) -> Option<&[u8]> {
        let start = usize::try_from(offset.unwrap_or(0)).ok()?;
        let end = start.checked_add(usize::try_from(length).ok()?)?;
        self.buffers.get(buffer.get())?.get(start..end)
    }

    /// Whether a buffer declares a length but has no bytes: a placeholder of
    /// meshopt compression, or a buffer the file does not supply. Such
    /// buffers are written back as they are.
    pub(crate) fn has_no_data(&self, index: usize) -> bool {
        self.buffers.get(index).is_none_or(Vec::is_empty)
            && self
                .document
                .buffers
                .get(index)
                .is_some_and(|buffer| buffer.byte_length > 0)
    }

    /// The buffer new data goes to: the last one with inline data, created if needed.
    fn target_buffer(&mut self) -> usize {
        self.buffers.resize(self.document.buffers.len(), Vec::new());
        let usable = (0..self.buffers.len())
            .rev()
            .find(|index| self.document.buffers[*index].uri.is_none() && !self.has_no_data(*index));
        usable.unwrap_or_else(|| {
            self.document.buffers.push(Buffer::default());
            self.buffers.push(Vec::new());
            self.buffers.len() - 1
        })
    }

    /// Appends bytes as a new buffer view, aligned to four bytes.
    pub fn add_view(
        &mut self,
        bytes: &[u8],
        stride: Option<u64>,
        target: Option<u32>,
    ) -> Index<BufferView> {
        let index = self.target_buffer();
        let data = &mut self.buffers[index];
        data.resize(data.len().next_multiple_of(4), 0);
        let offset = data.len() as u64;
        data.extend_from_slice(bytes);
        self.document.buffers[index].byte_length = data.len() as u64;
        self.document.push(BufferView {
            buffer: Index::new(index as u32),
            byte_offset: (offset != 0).then_some(offset),
            byte_length: bytes.len() as u64,
            byte_stride: stride,
            target,
            ..BufferView::default()
        })
    }

    /// Writes the asset, as `.glb` or as `.gltf` with its files beside it,
    /// depending on the extension of `path`.
    ///
    /// A `.gltf` that is already there is replaced together with the files it
    /// names. Any other file in the way is left alone: the new one gets a
    /// numbered name, and the document refers to that. See [`Asset::to_gltf`]
    /// for uncompressed copies; the link to one stays when the replaced file
    /// has it too.
    pub fn save(&self, path: impl AsRef<Path>) -> Result<()> {
        let path = path.as_ref();
        let failed =
            |path: &Path, error: std::io::Error| Error::Io(path.display().to_string(), error);
        let extension = path
            .extension()
            .map(|extension| extension.to_ascii_lowercase());
        if extension.is_some_and(|extension| extension == "gltf") {
            let stem = path
                .file_stem()
                .map_or_else(|| "buffer".into(), |stem| stem.to_string_lossy());
            let base = path.parent().unwrap_or(Path::new(""));
            let replaced: Option<Document> = std::fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice(json_of(&bytes).ok()?).ok());
            let owned: BTreeSet<String> = replaced.iter().flat_map(external_paths).collect();
            let taken = |file: &str, bytes: &[u8]| {
                let target = base.join(file);
                let same = |size: u64| {
                    size == bytes.len() as u64
                        && std::fs::read(&target).is_ok_and(|found| found == bytes)
                };
                !owned.contains(&path_key(&percent_encode(file)))
                    && std::fs::metadata(&target).is_ok_and(|found| !same(found.len()))
            };
            let in_place = |buffer: &Buffer| {
                let mut old = replaced.iter().flat_map(|document| &document.buffers);
                let file = buffer.uri.as_deref().map(output_path);
                old.any(|old| old.uri == buffer.uri && old.byte_length == buffer.byte_length)
                    && file.is_some_and(|file| file.is_ok_and(|file| base.join(file).is_file()))
            };
            let output = self.gltf_files(&stem, &taken, &in_place)?;
            for (name, bytes) in &output.files {
                let target = base.join(name);
                if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent).map_err(|error| failed(parent, error))?;
                }
                std::fs::write(&target, bytes).map_err(|error| failed(&target, error))?;
            }
            std::fs::write(path, &output.json).map_err(|error| failed(path, error))
        } else {
            std::fs::write(path, self.to_glb()?).map_err(|error| failed(path, error))
        }
    }

    /// Encodes a self-contained `.glb`: all buffers joined into the binary
    /// chunk, external images embedded.
    pub fn to_glb(&self) -> Result<Vec<u8>> {
        let mut asset = self.clone();
        asset.embed_images()?;
        asset.join_buffers()?;
        let mut json = serde_json::to_vec(&asset.document)?;
        json.resize(json.len().next_multiple_of(4), b' ');
        let has_bin = asset
            .document
            .buffers
            .first()
            .is_some_and(|_| !asset.has_no_data(0));
        let mut bin = if has_bin {
            std::mem::take(&mut asset.buffers[0])
        } else {
            Vec::new()
        };
        bin.resize(bin.len().next_multiple_of(4), 0);
        let mut chunks: Vec<(u32, &[u8])> = vec![(CHUNK_JSON, &json)];
        if !bin.is_empty() {
            chunks.push((CHUNK_BIN, &bin));
        }
        for (kind, data) in &asset.extra_chunks {
            chunks.push((*kind, data));
        }
        let total = chunks.iter().try_fold(12u32, |total, (_, data)| {
            let length = u32::try_from(data.len().next_multiple_of(4)).ok()?;
            total.checked_add(length)?.checked_add(8)
        });
        let total = total.ok_or_else(|| {
            Error::Limit("a GLB file cannot exceed 4 GiB; write .gltf instead".into())
        })?;
        let mut output = Vec::with_capacity(total as usize);
        for word in [GLB_MAGIC, 2, total] {
            output.extend_from_slice(&word.to_le_bytes());
        }
        for (kind, data) in chunks {
            let padded = data.len().next_multiple_of(4);
            output.extend_from_slice(&(padded as u32).to_le_bytes());
            output.extend_from_slice(&kind.to_le_bytes());
            output.extend_from_slice(data);
            output.resize(output.len() + padded - data.len(), 0);
        }
        Ok(output)
    }

    /// Encodes a `.gltf` and its files. Buffers and images keep their URI
    /// unless two of them would write different bytes to the same file;
    /// a buffer without one is written as `<name>.bin`. The uncompressed copy
    /// some meshopt files have beside them is never loaded, so the link to it
    /// goes and the compression becomes required.
    pub fn to_gltf(&self, name: &str) -> Result<Files> {
        self.gltf_files(name, &|_, _| false, &|_| false)
    }

    /// [`Asset::to_gltf`], avoiding the paths `taken` reports for the bytes
    /// and keeping the links to uncompressed copies that are `in_place`.
    fn gltf_files(
        &self,
        name: &str,
        taken: &dyn Fn(&str, &[u8]) -> bool,
        in_place: &dyn Fn(&Buffer) -> bool,
    ) -> Result<Files> {
        let mut document = self.document.clone();
        // Names chosen here also differ in more than case, which some file
        // systems ignore.
        let folded = |path: &str| path_key(&percent_encode(path)).to_lowercase();
        let mut used: BTreeSet<String> = external_paths(&document)
            .map(|path| path.to_lowercase())
            .collect();
        let document_path = folded(&format!("{name}.gltf"));
        used.insert(document_path.clone());
        let mut files: Vec<(String, Vec<u8>)> = Vec::new();
        let mut written: HashMap<String, usize> = HashMap::new();
        // Returns the path the bytes ended up at; a fresh one is not shared.
        let mut write = |path: String, data: &[u8], fresh: bool| -> String {
            let key = path_key(&percent_encode(&path));
            let usable = if fresh {
                used.insert(folded(&path))
            } else {
                match written.get(&key) {
                    Some(position) if files[*position].1 == data => return path,
                    Some(_) => false,
                    None => key.to_lowercase() != document_path,
                }
            };
            let path = if usable && !taken(&path, data) {
                path
            } else {
                let free = |path: &String| used.insert(folded(path)) && !taken(path, data);
                (1..)
                    .map(|number| numbered(&path, number))
                    .find(free)
                    .unwrap_or(path)
            };
            written.insert(path_key(&percent_encode(&path)), files.len());
            files.push((path.clone(), data.to_vec()));
            path
        };
        let mut fallback = false;
        for (index, buffer) in document.buffers.iter_mut().enumerate() {
            if self.has_no_data(index) {
                let external = buffer.uri.as_deref().is_some_and(|uri| !is_data_uri(uri));
                if external && is_fallback(buffer) && !in_place(buffer) {
                    buffer.uri = None;
                    fallback = true;
                }
                continue;
            }
            let data = self
                .buffers
                .get(index)
                .ok_or_else(|| Error::Missing(format!("data of buffer {index}")))?;
            buffer.byte_length = data.len() as u64;
            match &buffer.uri {
                Some(uri) if is_data_uri(uri) => {
                    buffer.uri = Some(encode_data_uri("application/octet-stream", data));
                }
                Some(uri) => {
                    let path = output_path(uri)?;
                    let actual = write(path.clone(), data, false);
                    if actual != path {
                        buffer.uri = Some(percent_encode(&actual));
                    }
                }
                None => {
                    let path = write(format!("{name}.bin"), data, true);
                    buffer.uri = Some(percent_encode(&path));
                }
            }
        }
        if fallback {
            require_compression(&mut document);
        }
        let mut images: HashMap<String, Vec<&mut Image>> = HashMap::new();
        for image in &mut document.images {
            if let Some(uri) = image.uri.clone() {
                images.entry(uri).or_default().push(image);
            }
        }
        for (uri, data) in &self.files {
            let Some(users) = images.get_mut(uri) else {
                continue;
            };
            let path = output_path(uri)?;
            let actual = write(path.clone(), data, false);
            if actual != path {
                for image in users {
                    image.uri = Some(percent_encode(&actual));
                }
            }
        }
        let mut json = serde_json::to_vec_pretty(&document)?;
        json.push(b'\n');
        Ok(Files { json, files })
    }

    /// Moves external and data-URI images into buffer views. Images that
    /// could not be read keep their URI.
    pub fn embed_images(&mut self) -> Result<()> {
        // Images that share a file share its view.
        let mut embedded: HashMap<String, (Index<BufferView>, Option<&str>)> = HashMap::new();
        for position in 0..self.document.images.len() {
            let index = Index::<Image>::new(position as u32);
            let image = &self.document[index];
            let Some(uri) = image.uri.clone() else {
                continue;
            };
            let external = self.files.contains_key(&uri);
            if !external && self.missing_files.contains_key(&uri) {
                continue;
            }
            let known = embedded.get(&uri).copied();
            let sniffed = match known {
                Some((_, sniffed)) => sniffed,
                None => sniff_image(&self.image_bytes(index)?),
            };
            let mime = sniffed
                .map(str::to_owned)
                .or_else(|| image.mime_type.clone())
                .ok_or_else(|| {
                    Error::Unsupported(format!("image {position} has an unknown format"))
                })?;
            let view = match known {
                Some((view, _)) => view,
                None => {
                    let bytes = self.image_bytes(index)?.into_owned();
                    self.add_view(&bytes, None, None)
                }
            };
            if external {
                embedded.insert(uri, (view, sniffed));
            }
            let image = &mut self.document[index];
            image.uri = None;
            image.mime_type = Some(mime);
            image.buffer_view = Some(view);
        }
        let images = self.document.images.iter();
        let named: BTreeSet<&str> = images.filter_map(|image| image.uri.as_deref()).collect();
        self.files.retain(|uri, _| named.contains(uri.as_str()));
        Ok(())
    }

    /// Moves embedded images out to files named after the image, for a
    /// readable `.gltf`.
    pub fn extract_images(&mut self, directory: &str) -> Result<()> {
        let mut budget = Budget::new(self);
        // The last number tried for each name.
        let mut attempts: HashMap<String, usize> = HashMap::new();
        // Names must differ in more than case, which some file systems ignore.
        let mut used: BTreeSet<String> = external_paths(&self.document)
            .chain(self.files.keys().map(|uri| path_key(uri)))
            .map(|path| path.to_lowercase())
            .collect();
        for position in 0..self.document.images.len() {
            let index = Index::<Image>::new(position as u32);
            let image = &self.document[index];
            if image.uri.as_ref().is_some_and(|uri| !is_data_uri(uri)) {
                continue;
            }
            let bytes = self.image_bytes(index)?;
            budget.spend(bytes.len())?;
            let bytes = bytes.into_owned();
            let mime = sniff_image(&bytes).or(image.mime_type.as_deref());
            let extension = match mime {
                Some("image/png") => "png",
                Some("image/jpeg") => "jpg",
                Some("image/webp") => "webp",
                Some("image/avif") => "avif",
                Some("image/ktx2") => "ktx2",
                Some("image/vnd-ms.dds") => "dds",
                _ => "bin",
            };
            let stem: String = image
                .name
                .clone()
                .unwrap_or_else(|| format!("image{position}"))
                .chars()
                .map(|c| {
                    if c.is_alphanumeric() || "-_.".contains(c) {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let stem = match stem.trim_matches('.') {
                "" => format!("image{position}"),
                stem => stem.to_owned(),
            };
            let prefix = if directory.is_empty() {
                String::new()
            } else {
                format!("{}/", directory.trim_end_matches('/'))
            };
            let path = format!("{prefix}{stem}.{extension}");
            let mut uri = percent_encode(&path);
            let attempt = attempts.entry(uri.clone()).or_insert(0usize);
            while !used.insert(path_key(&uri).to_lowercase()) {
                *attempt += 1;
                uri = percent_encode(&numbered(&path, *attempt));
            }
            self.files.insert(uri.clone(), bytes);
            let image = &mut self.document[index];
            image.uri = Some(uri);
            image.buffer_view = None;
            image.mime_type = None;
        }
        Ok(())
    }

    /// Joins every buffer into buffer 0, keeping placeholders after it, and
    /// drops buffer URIs. This is the layout a `.glb` needs. Refuses when that
    /// moves data an unknown extension locates by its buffer.
    pub fn join_buffers(&mut self) -> Result<()> {
        let count = self.document.buffers.len();
        if self.buffers.len() != count {
            return Err(invalid("the asset has no data for some buffers"));
        }
        let placeholder: Vec<bool> = (0..count).map(|index| self.has_no_data(index)).collect();
        if count == 0 || placeholder.iter().all(|flag| *flag) {
            return Ok(());
        }
        if count > 1 {
            let unknown = self.document.unknown_buffer_extensions();
            if !unknown.is_empty() {
                return Err(Error::UnknownExtensions(unknown));
            }
        }
        // Where each buffer goes. Nothing moves before every view is known to
        // have a buffer, so that an error leaves the data alone.
        let mut moved = vec![(0u32, 0u64); count];
        let (mut length, mut kept) = (0usize, 0u32);
        for index in 0..count {
            if placeholder[index] {
                kept += 1;
                moved[index] = (kept, 0);
            } else {
                length = length.next_multiple_of(4);
                moved[index] = (0, length as u64);
                length += self.buffers[index].len();
            }
        }
        let field = |payload: &serde_json::Value, name: &str| payload.get(name)?.as_u64();
        let target = |payload: &serde_json::Value| {
            let index = usize::try_from(field(payload, "buffer")?).ok()?;
            Some((index, *moved.get(index)?))
        };
        // Bytes past the end of one buffer would be those of the next.
        let within = |buffer: usize, offset: Option<u64>, length: u64| {
            let end = offset.unwrap_or(0).checked_add(length);
            placeholder[buffer] || end.is_some_and(|end| end <= self.buffers[buffer].len() as u64)
        };
        for (index, view) in self.document.buffer_views.iter().enumerate() {
            let buffer = view.buffer.get();
            if buffer >= count {
                return Err(Error::Missing(format!("buffer {buffer}")));
            }
            let mut inside = within(buffer, view.byte_offset, view.byte_length);
            for payload in MESHOPT_EXTENSIONS
                .iter()
                .filter_map(|name| view.extensions.get(*name))
            {
                let length = field(payload, "byteLength").unwrap_or(0);
                inside &= target(payload).is_some_and(|(buffer, _)| {
                    within(buffer, field(payload, "byteOffset"), length)
                });
            }
            if !inside && count > 1 {
                return Err(invalid(format!("buffer view {index} exceeds its buffer")));
            }
        }
        for view in &mut self.document.buffer_views {
            let (buffer, shift) = moved[view.buffer.get()];
            view.buffer = Index::new(buffer);
            shift_offset(&mut view.byte_offset, shift);
            for name in MESHOPT_EXTENSIONS {
                let Some(payload) = view.extensions.get_mut(name) else {
                    continue;
                };
                let Some((_, (buffer, shift))) = target(payload) else {
                    continue;
                };
                let offset = field(payload, "byteOffset").unwrap_or(0);
                payload["buffer"] = buffer.into();
                payload["byteOffset"] = offset.saturating_add(shift).into();
            }
        }
        let mut joined: Vec<u8> = Vec::new();
        let mut kept = Vec::new();
        let mut fallback = false;
        for index in 0..count {
            if placeholder[index] {
                let mut buffer = self.document.buffers[index].clone();
                fallback |= buffer.uri.take().is_some();
                kept.push(buffer);
            } else if joined.is_empty() {
                joined = std::mem::take(&mut self.buffers[index]);
            } else {
                joined.resize(joined.len().next_multiple_of(4), 0);
                joined.append(&mut self.buffers[index]);
            }
        }
        let first = (0..count).find(|index| !placeholder[*index]).unwrap_or(0);
        let mut main = self.document.buffers[first].clone();
        main.uri = None;
        main.byte_length = joined.len() as u64;
        self.document.buffers = std::iter::once(main).chain(kept).collect();
        self.buffers = vec![Vec::new(); self.document.buffers.len()];
        self.buffers[0] = joined;
        if fallback {
            require_compression(&mut self.document);
        }
        Ok(())
    }
}

/// For a document that lost the copy of the data for readers that do not know
/// the compression.
fn require_compression(document: &mut Document) {
    for name in MESHOPT_EXTENSIONS {
        if document.extensions_used.iter().any(|used| used == name) {
            document.use_extension(name, true);
        }
    }
}

fn shift_offset(offset: &mut Option<u64>, shift: u64) {
    if shift != 0 {
        *offset = Some(offset.unwrap_or(0).saturating_add(shift));
    }
}

/// The paths of the external files a document names.
fn external_paths(document: &Document) -> impl Iterator<Item = String> + '_ {
    let buffers = document.buffers.iter().map(|buffer| &buffer.uri);
    let images = document.images.iter().map(|image| &image.uri);
    let uris = buffers.chain(images).filter_map(Option::as_deref);
    uris.filter(|uri| !is_data_uri(uri)).map(path_key)
}

/// The relative path to write a URI to, refusing anything that would leave
/// the output directory.
fn output_path(uri: &str) -> Result<String> {
    let refuse = |reason: &str| Error::Uri(uri.to_owned(), reason.to_owned());
    let path = percent_decode(uri)
        .ok_or_else(|| refuse("invalid percent escape"))?
        .replace('\\', "/");
    let mut depth = 0i32;
    for part in Path::new(&path).components() {
        match part {
            PathPart::Normal(_) => depth += 1,
            PathPart::CurDir => {}
            PathPart::ParentDir => depth -= 1,
            _ => return Err(refuse("not a relative path")),
        }
        if depth < 0 {
            return Err(refuse("would be written outside the output directory"));
        }
    }
    if path
        .split('/')
        .next()
        .is_some_and(|part| part.contains(':'))
    {
        return Err(refuse("not a relative path"));
    }
    Ok(path)
}

fn shorten(uri: &str) -> String {
    uri.chars().take(48).collect::<String>() + "..."
}

/// Recognises an image by its first bytes.
pub fn sniff_image(bytes: &[u8]) -> Option<&'static str> {
    Some(match bytes {
        [0x89, b'P', b'N', b'G', ..] => "image/png",
        [0xff, 0xd8, 0xff, ..] => "image/jpeg",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => "image/webp",
        [0xab, b'K', b'T', b'X', b' ', b'2', b'0', 0xbb, ..] => "image/ktx2",
        [b'D', b'D', b'S', b' ', ..] => "image/vnd-ms.dds",
        [_, _, _, _, b'f', b't', b'y', b'p', b'a', b'v', b'i', b'f' | b's', ..] => "image/avif",
        _ => return None,
    })
}

pub(crate) struct Glb<'a> {
    pub json: &'a [u8],
    pub bin: Option<&'a [u8]>,
    pub extra: Vec<(u32, &'a [u8])>,
}

/// The JSON of a `.gltf` or `.glb`.
pub(crate) fn json_of(bytes: &[u8]) -> Result<&[u8]> {
    let json = if bytes.starts_with(b"glTF") {
        parse_glb(bytes)?.json
    } else {
        bytes
    };
    Ok(json.strip_prefix(b"\xef\xbb\xbf").unwrap_or(json))
}

pub(crate) fn parse_glb(bytes: &[u8]) -> Result<Glb<'_>> {
    let word = |offset: usize| -> Option<u32> {
        let bytes = bytes.get(offset..offset.checked_add(4)?)?;
        Some(u32::from_le_bytes(bytes.try_into().ok()?))
    };
    let (Some(GLB_MAGIC), Some(version), Some(length)) = (word(0), word(4), word(8)) else {
        return Err(Error::Glb("truncated header"));
    };
    if version != 2 {
        return Err(Error::Glb("only version 2 is supported"));
    }
    let length = length as usize;
    if length > bytes.len() {
        return Err(Error::Glb("the file is shorter than its header says"));
    }
    if length < 20 {
        return Err(Error::Glb("no JSON chunk"));
    }
    let mut chunks = Vec::new();
    let mut offset = 12;
    while offset < length {
        let (Some(size), Some(kind)) = (word(offset), word(offset + 4)) else {
            return Err(Error::Glb("truncated chunk header"));
        };
        let start = offset + 8;
        let end = start
            .checked_add(size as usize)
            .filter(|end| *end <= length)
            .ok_or(Error::Glb("a chunk is longer than the file"))?;
        chunks.push((kind, &bytes[start..end]));
        // Tolerate chunks whose length was written unpadded.
        offset = end.next_multiple_of(4);
    }
    let mut chunks = chunks.into_iter();
    let Some((CHUNK_JSON, json)) = chunks.next() else {
        return Err(Error::Glb("the first chunk is not JSON"));
    };
    let mut bin = None;
    let mut extra = Vec::new();
    for (position, (kind, data)) in chunks.enumerate() {
        if kind == CHUNK_BIN && position == 0 {
            bin = Some(data);
        } else {
            extra.push((kind, data));
        }
    }
    Ok(Glb { json, bin, extra })
}
