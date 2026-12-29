# Third-party notices

No code of another project is copied into this crate. It depends on:

| Crate | Use | Licence |
|---|---|---|
| `serde`, `serde_json` | JSON | MIT OR Apache-2.0 |
| `indexmap` | Maps that keep the order of the file | Apache-2.0 OR MIT |
| `meshoptimizer-rs` (feature `meshopt`) | meshopt codec, a port of [meshoptimizer](https://github.com/zeux/meshoptimizer) | MIT |
| `draco-core` (feature `draco`) | Draco decoder, a port of [Draco](https://github.com/google/draco) | Apache-2.0 |

Their own dependencies are under MIT, Apache-2.0, Zlib, Unlicense or
Unicode-3.0.

The codes and tolerances of the validation follow the
[Khronos glTF Validator](https://github.com/KhronosGroup/glTF-Validator)
(Apache-2.0), whose published issue list and behaviour served as the reference.
