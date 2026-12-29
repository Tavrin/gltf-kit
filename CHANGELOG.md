# Changelog

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and the crate uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.0] - 2026-12-29

### Added

- `Asset` and `Document`: load, edit and save `.gltf` and `.glb` files without
  losing unknown content.
- Accessor reading and writing, meshopt and Draco decoding, meshopt encoding,
  dequantisation.
- `prune`, `dedup`, `compact`, `merge`, `join_scenes`, `sparsify_morphs`.
- `join_meshes` and `instance_meshes` for fewer draw calls, `thin_animations`
  and `drop_unused_attributes` for smaller files.
- `validate` with the codes of the Khronos validator.
