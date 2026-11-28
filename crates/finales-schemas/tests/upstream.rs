//! Fidelity checks against the files published in BIG-MAP/FINALES2_schemas.

use finales_core::schema::{describe, validate};
use finales_core::{FromJson, Json, ToJson};
use finales_schemas::{capabilities, capability};
use std::fs;
use std::path::{Path, PathBuf};

fn upstream() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/upstream")
}

fn read(path: &Path) -> Json {
    let text = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    Json::parse(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

fn json_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for entry in fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            found.extend(json_files(&path));
        } else if path.extension().is_some_and(|e| e == "json") {
            found.push(path);
        }
    }
    found.sort();
    found
}

/// The Rust models generate the upstream schemas exactly, including the
/// order of keys.
#[test]
fn generated_schemas_are_identical_to_upstream() {
    let files = json_files(&upstream().join("serialized_quantities"));
    assert_eq!(files.len(), 13);
    assert_eq!(capabilities().len(), 13);
    for file in files {
        let expected = read(&file);
        let quantity = expected["quantity"].as_str().unwrap();
        let method = expected["method"].as_str().unwrap();
        let ours = capability(quantity, method)
            .unwrap_or_else(|| panic!("no Rust capability for {quantity}/{method}"))
            .to_json();
        // Pretty-printing preserves key order, so this is stricter than
        // structural equality.
        assert_eq!(ours.to_pretty(), expected.to_pretty(), "{quantity}/{method} differs from {}", file.display());
    }
}

#[test]
fn every_schema_passes_the_hygiene_check() {
    for c in capabilities() {
        finales_core::schema::check_schema(&c.input_schema).unwrap();
        finales_core::schema::check_schema(&c.output_schema).unwrap();
    }
}

/// Upstream's example requests are valid against the generated input
/// schemas.
#[test]
fn upstream_example_requests_validate() {
    let files = json_files(&upstream().join("examples/requests"));
    assert!(files.len() >= 10);
    for file in files {
        let request = read(&file);
        let quantity = request["quantity"].as_str().unwrap();
        for method in request["methods"].as_array().unwrap() {
            let method = method.as_str().unwrap();
            let schema = capability(quantity, method).unwrap().input_schema;
            let parameters = &request["parameters"][method];
            if let Err(violations) = validate(&schema, parameters) {
                panic!("{}: {}", file.display(), describe(&violations));
            }
        }
    }
}

/// Upstream's example results, checked against the generated output
/// schemas. Several of them do not match the schema they illustrate, which
/// FINALES2 never notices because it validates only the parameters of a
/// result, not its data. The mismatches are pinned here so that the server's
/// result-validation modes are tested against real payloads and a change
/// upstream gets noticed.
#[test]
fn upstream_example_results_validate_except_for_known_mismatches() {
    let known_mismatches: &[(&str, &str)] = &[
        ("capacity/cycling.json", "/channel_list: is required; /cell_info: is required"),
        (
            "cell_assembly/autobass_assembly.json",
            "/batch_output/0/cell: is required; /batch_output/1/cell: is required; \
             /batch_output/2/cell: is required; /batch_output/3/cell: is required; \
             /batch_output/4/cell: is required; /batch_output/5/cell: is required; \
             /batch_output/6/cell: is required; /batch_output/7/cell: is required",
        ),
        (
            "degradationEOL/degradation_model.json",
            "/degradationEOL/cell_info: is required; /degradationEOL/meta/success: expected boolean, got string",
        ),
        ("degradationEOL/degradation_workflow.json", "/degradationEOL/1/meta/success: expected boolean, got string"),
        // `actual_new_location` is wrapped in an extra {"Location": …} level.
        ("transport/service.json", "/actual_new_location/address: is required"),
    ];
    let root = upstream().join("examples/results");
    let mut report = Vec::new();
    for file in json_files(&root) {
        let result = read(&file);
        let quantity = result["quantity"].as_str().unwrap();
        let method = result["method"][0].as_str().unwrap();
        let capability = capability(quantity, method).unwrap();
        let relative = file.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");

        if let Err(violations) = validate(&capability.input_schema, &result["parameters"][method]) {
            report.push(format!("(\"{relative} parameters\", \"{}\"),", describe(&violations)));
        }
        if let Err(violations) = validate(&capability.output_schema, &result["data"]) {
            report.push(format!("(\"{relative}\", \"{}\"),", describe(&violations)));
        }
    }
    let expected: Vec<String> =
        known_mismatches.iter().map(|(name, reason)| format!("(\"{name}\", \"{reason}\"),")).collect();
    assert_eq!(report, expected, "\n{}\n", report.join("\n"));
}

/// Typed structs read the upstream examples and write them back unchanged.
#[test]
fn typed_models_round_trip_upstream_examples() {
    use finales_schemas::input::conductivity::ConductivityInput;
    use finales_schemas::input::transport::TransportInput;
    use finales_schemas::output::conductivity::TwoElectrodeOutput;

    let request = read(&upstream().join("examples/requests/conductivity/two_electrode.json"));
    let raw = &request["parameters"]["two_electrode"];
    let typed = ConductivityInput::from_json(raw).unwrap();
    assert_eq!(typed.formulation.len(), 4);
    assert_eq!(typed.formulation[0].chemical.inchi_key, "AXPLOJNSKRXQPA-UHFFFAOYSA-N");
    assert_eq!(typed.temperature, Some(298.15));
    assert_eq!(&typed.to_json(), raw);

    let result = read(&upstream().join("examples/results/conductivity/two_electrode.json"));
    let typed = TwoElectrodeOutput::from_json(&result["data"]).unwrap();
    assert_eq!(typed.conductivity.values, vec![0.6]);
    assert!(typed.conductivity.meta.success);
    assert_eq!(typed.run_info.chemicals_info.as_ref().unwrap().len(), 4);
    assert_eq!(&typed.to_json(), &result["data"]);

    let transport = read(&upstream().join("examples/requests/transport/transport_service.json"));
    let typed = TransportInput::from_json(&transport["parameters"]["transport_service"]).unwrap();
    assert_eq!(typed.destination.detail_1.as_deref(), Some("AutoBASS"));
}

#[test]
fn decoding_reports_the_path_of_the_problem() {
    use finales_schemas::input::conductivity::ConductivityInput;
    let bad = Json::parse(r#"{"formulation":[{"chemical":{"SMILES":"CO"},"fraction":1,"fraction_type":"molPerMol"}]}"#)
        .unwrap();
    let error = ConductivityInput::from_json(&bad).unwrap_err();
    assert_eq!(error.to_string(), "formulation.0.chemical.InChIKey: missing required field");
}
