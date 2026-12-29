//! Read, edit, write and validate glTF 2.0 without losing data.
//!
//! An [`Asset`] is the JSON [`Document`] as plain structs plus the binary
//! data. Whatever this crate does not understand (unknown extensions, extra
//! properties, custom GLB chunks) is kept and written back.
//!
//! ```
//! use gltf_kit::{Asset, Mesh, Node, Primitive, Scene, ARRAY_BUFFER};
//!
//! let mut asset = Asset::new("my exporter");
//! let positions = [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
//! let accessor = asset.add_vectors(&positions, Some(ARRAY_BUFFER), true)?;
//! let mesh = asset.document.push(Mesh {
//!     primitives: vec![Primitive {
//!         attributes: [("POSITION".to_owned(), accessor)].into_iter().collect(),
//!         ..Primitive::default()
//!     }],
//!     ..Mesh::default()
//! });
//! let node = asset.document.push(Node { mesh: Some(mesh), ..Node::default() });
//! let scene = asset.document.push(Scene { nodes: vec![node], ..Scene::default() });
//! asset.document.scene = Some(scene);
//!
//! assert!(asset.validate().is_valid());
//! let glb = asset.to_glb()?;
//! let back = Asset::from_slice(&glb)?;
//! assert_eq!(back.read_vectors::<3>(accessor)?, positions);
//! # Ok::<(), gltf_kit::Error>(())
//! ```
//!
//! # Untrusted files
//!
//! A file cannot name anything outside its directory ([`Directory`], which
//! follows symbolic links), allocations are bounded by [`Limits`], and
//! malformed content is an [`Error`], not a panic. The crate contains no
//! `unsafe` code. Indexing a [`Document`] with an [`Index`] panics when it is
//! out of range, like a slice; use [`Document::get`] or [`Asset::validate`]
//! first.

#[cfg(doctest)]
#[doc = include_str!("../README.md")]
struct Readme;

mod accessor;
mod asset;
mod batch;
mod decode;
#[cfg(feature = "meshopt")]
mod encode;
mod error;
mod image;
mod model;
mod ops;
mod refs;
mod thin;
mod uri;
mod validate;

pub use accessor::Format;
pub use asset::{sniff_image, Asset, Directory, Files, Limits, NoFiles, Resolver};
pub use batch::JoinOptions;
#[cfg(feature = "meshopt")]
pub use encode::CompressOptions;
pub use error::{Error, Result};
pub use image::image_size;
pub use model::*;
pub use ops::Removed;
pub use refs::Kind;
pub use validate::{validate_slice, Issue, Report, Severity};

impl Asset {
    /// An empty glTF 2.0 asset.
    pub fn new(generator: &str) -> Self {
        Self {
            document: Document {
                asset: AssetInfo {
                    version: "2.0".into(),
                    generator: Some(generator.to_owned()),
                    ..AssetInfo::default()
                },
                ..Document::default()
            },
            ..Self::default()
        }
    }
}
