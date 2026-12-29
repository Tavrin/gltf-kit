# gltf-kit

Read, edit, write and validate glTF 2.0 (`.gltf` and `.glb`) in Rust, without
losing data.

- **Nothing is dropped.** Unknown extensions, extra properties and custom GLB
  chunks are kept and written back. Loading and saving all 339 files of the
  Khronos sample collection yields the same JSON, accessors and images.
- **Editing is safe.** The document is plain structs you change directly.
  Removing, merging and deduplicating objects renumbers every reference,
  including those inside extensions. If a file uses an extension this crate
  does not know and that may hold references, these operations refuse instead
  of breaking it.
- **Validation built in.** `Asset::validate` reports problems with the codes
  of the [Khronos validator](https://github.com/KhronosGroup/glTF-Validator).
- **Compressed files.** Decodes meshopt (`EXT_` and `KHR_`) and Draco, and
  encodes `EXT_meshopt_compression`.
- **No `unsafe`,** no C or C++ dependencies.

```toml
[dependencies]
gltf-kit = "0.1"
```

```rust,no_run
use gltf_kit::Asset;

let mut asset = Asset::open("chair.glb")?;
for material in &mut asset.document.materials {
    material.double_sided = None;
}
asset.dedup()?;
asset.prune()?;
let report = asset.validate();
assert!(report.is_valid(), "{:?}", report.issues);
asset.save("chair-clean.glb")?;
# Ok::<(), gltf_kit::Error>(())
```

The [`gltf`](https://crates.io/crates/gltf) crate is the established reader.
Use it when you only load files. This crate is for programs that also change
or write them: exporters, optimisers, importers and asset checks.

## Operations

| Method | Effect |
|---|---|
| `open`, `from_slice` | Load a file, or bytes with a `Resolver` for external files |
| `save`, `to_glb`, `to_gltf` | Write; the extension of the path picks the form |
| `read_vectors`, `read_floats`, `read_integers`, `read_triangles` | Read accessors, with stride, normalisation and sparse data resolved |
| `add_vectors`, `add_indices`, `add_accessor`, `add_view`, `set_image` | Append data |
| `decompress`, `dequantize`, `compress` | Convert to and from compressed geometry |
| `dedup`, `prune`, `compact` | Remove duplicate objects, unused objects and unused bytes |
| `merge`, `join_scenes` | Combine files |
| `join_meshes`, `instance_meshes` | Fewer draw calls: join still meshes that share a material, draw repeated ones with `EXT_mesh_gpu_instancing` |
| `thin_animations`, `drop_unused_attributes` | Drop keyframes and vertex data that change nothing |
| `sparsify_morphs` | Store mostly-zero morph targets sparsely |
| `embed_images`, `extract_images`, `join_buffers` | Move data between files |
| `validate`, `validate_slice` | Report problems |

## Validation compared with the Khronos validator

`validate` agrees with version 2.0.0-dev.3.10 on which of the 339 sample files
are valid. On 1800 deliberately broken files, the verdict differed for twelve.
Differences to know about:

- JSON of the wrong type or shape stops with one `TYPE_MISMATCH` or
  `INVALID_JSON` error; the Khronos validator lists several.
- Image contents are not decoded, only their headers.
- Of the parameters of extensions only the references are checked, not the
  types and ranges of other values.
- An accessor without a buffer view holds zeros, and its bounds are checked
  against them; the Khronos validator skips it.
- `UNSUPPORTED_EXTENSION` names the extensions whose indices this crate does
  not know; the Khronos validator names those it cannot validate.
- Codes that start with `KIT_` are this crate's own.

## Limits

- Draco is decoded, not encoded.
- Rust 1.88 or later.
- Properties with no meaning are not kept: empty arrays, empty `extensions`
  objects and `null`. Neither is the binary chunk of a `.glb` that no buffer
  refers to.

## Untrusted files

A file cannot name anything outside its own directory, allocations are bounded
by `Limits`, and malformed input is an error. Symbolic links inside the
directory are followed: do not load from an unpacked archive that may contain
them. `fuzz/` holds the fuzz target.

## Licence

MIT or Apache-2.0, at your option. Dependencies are listed in
[THIRD-PARTY.md](THIRD-PARTY.md).
