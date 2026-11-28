# Upstream fixtures

These files are copied unchanged from
[BIG-MAP/FINALES2_schemas](https://github.com/BIG-MAP/FINALES2_schemas)
(`src/FINALES2_schemas/serialized_quantities` and `examples`), commit of
2024-05-08, under the MIT license in `LICENSE`.

`serialized_quantities/` is what pydantic generated from the upstream Python
classes. The tests in `../upstream.rs` check that the Rust models in this
crate generate exactly the same schemas, and that the upstream example
requests and results validate against them.
