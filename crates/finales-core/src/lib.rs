//! Foundation for finales-rs.
//!
//! Everything in the workspace builds on these modules, and none of them
//! depends on anything outside the Rust standard library:
//!
//! * [`json`] — JSON value, parser, writer and conversion traits
//! * [`schema`] — JSON Schema validation, the contract language of FINALES
//! * [`feel`] — the FEEL expression subset used in process models and forms
//! * [`xml`] — a namespace-aware XML reader for BPMN files
//! * [`regex`] — a bounded regular-expression engine
//! * [`time`] — UTC timestamps and ISO 8601 durations
//! * [`crypto`] — hashing, password storage, tokens, UUIDs

pub mod crypto;
pub mod feel;
pub mod json;
pub mod regex;
pub mod schema;
pub mod time;
pub mod xml;
pub mod zip;

pub use json::{FromJson, Json, JsonError, Map, ToJson};
pub use time::Timestamp;
