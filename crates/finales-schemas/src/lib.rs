//! The data contracts of FINALES, ported from `FINALES2_schemas`.
//!
//! A *capability* is a quantity that can be determined by a method, such as
//! `conductivity` by `two_electrode`. Each capability has a schema for the
//! parameters of a request and one for the data of a result. Upstream
//! defines these as pydantic classes; here they are Rust structs:
//!
//! * [`common`] — building blocks shared across capabilities
//! * [`input`] — request parameters, one module per quantity
//! * [`output`] — result data, one module per quantity
//!
//! Every struct converts to and from JSON, and [`Model::json_schema`] yields
//! the JSON Schema the server validates against. [`capabilities`] lists the
//! thirteen capabilities published upstream, ready to be registered.
//!
//! ```
//! use finales_core::ToJson;
//! use finales_schemas::common::{Chemical, FormulationComponent};
//! use finales_schemas::input::conductivity::ConductivityInput;
//!
//! let parameters = ConductivityInput {
//!     formulation: vec![FormulationComponent {
//!         chemical: Chemical { smiles: "COC(=O)OC".into(), inchi_key: "IEJIGPNLZYLLBP-UHFFFAOYSA-N".into() },
//!         fraction: 1.0,
//!         fraction_type: "molPerMol".into(),
//!     }],
//!     temperature: Some(298.15),
//! };
//! let capability = finales_schemas::capability("conductivity", "two_electrode").unwrap();
//! assert!(finales_core::schema::is_valid(&capability.input_schema, &parameters.to_json()));
//! ```

pub mod common;
pub mod input;
pub mod model;
pub mod output;
mod registry;

pub use model::Model;
pub use registry::capabilities;

use finales_core::{obj, Json};

/// A quantity/method pair with its request and result schemas.
#[derive(Clone, Debug, PartialEq)]
pub struct Capability {
    pub quantity: &'static str,
    pub method: &'static str,
    /// Schema of the request parameters (`json_schema_specifications`).
    pub input_schema: Json,
    /// Schema of the result data (`json_schema_result_output`).
    pub output_schema: Json,
}

impl Capability {
    pub fn of<I: Model, O: Model>(quantity: &'static str, method: &'static str) -> Capability {
        Capability { quantity, method, input_schema: I::json_schema(), output_schema: O::json_schema() }
    }

    /// The registration document, in the format `finales db add capability`
    /// reads and upstream publishes under `serialized_quantities/`.
    pub fn to_json(&self) -> Json {
        obj! {
            "quantity" => self.quantity,
            "method" => self.method,
            "json_schema_specifications" => self.input_schema,
            "json_schema_result_output" => self.output_schema,
            "is_active" => true,
        }
    }
}

/// Looks up one of the upstream capabilities.
pub fn capability(quantity: &str, method: &str) -> Option<Capability> {
    capabilities().into_iter().find(|c| c.quantity == quantity && c.method == method)
}
