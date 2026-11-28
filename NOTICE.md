# Where this comes from

The author of finales-rs and the contributors to the original FINALES 1
and FINALES 2 are named in `AUTHORS.md`.

finales-rs is a rewrite in Rust of software published by the BIG-MAP project
under the MIT license. Nothing of the Python code is included, but the design,
the API, the data contracts and several texts are theirs:

* **FINALES2** (https://github.com/BIG-MAP/FINALES2, Copyright (c) 2022
  BIG-MAP): the server. Routes, request and response bodies, status names,
  the command line and many error messages follow it. Three example files
  and two test cases are copied into `crates/finales-server/tests/upstream/`.
* **FINALES2_schemas** (https://github.com/BIG-MAP/FINALES2_schemas,
  Copyright (c) 2023 BIG-MAP): the capability schemas. The field
  descriptions in `crates/finales-schemas/src/{common,input,output}.rs` are
  its texts, verbatim, because they are part of the published schemas. Its
  serialized schemas and examples are copied into
  `crates/finales-schemas/tests/upstream/` and used as the reference the Rust
  models are tested against.
* The reference tenant in FINALES2 (`tenants/referenceTenant.py`) is the
  model for `crates/finales-tenant`. The tenants of the BIG-MAP demonstrator
  (ASAB, AutoBASS, the cycler, the degradation model, the transport tenant,
  the "Overlort" workflow tenant) were read to understand what the
  simulated tenants and the example processes should do; none of their code
  is included.

Each copied directory carries the upstream `LICENSE`.

The process side follows open standards and file formats: BPMN 2.0 (OMG),
the Zeebe extension elements of Camunda 8, the form-js JSON format, and FEEL
(from DMN, OMG). No Camunda code is included; "Camunda" is a trademark of
Camunda Services GmbH, and this project is not affiliated with it.

The bridges and the export were written from the public documentation of
the systems they talk to; no code of theirs is included, and this project
is not affiliated with any of them:

* **PerQueue** (https://asm-dtu.gitlab.io/perqueue/, DTU):
  `examples/tenants/perqueue_bridge.py` calls its Python interface.
  `tests/python/stand_ins/perqueue` is a stand-in written for the tests, not
  a copy.
* **eLabFTW** (https://www.elabftw.net, Deltablot):
  `examples/tenants/elabftw_booking.py` calls its REST API v2.
* **NOMAD** (https://nomad-lab.eu, FAIRmat): `finales export nomad` writes
  an upload in the format its documentation describes.
