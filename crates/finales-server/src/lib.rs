//! The finales-rs server.
//!
//! * [`broker`] — capabilities, tenants, requests and results: the FINALES2
//!   core, with [`limitations`] and [`templates`] ported alongside
//! * [`process`] — deployment and execution of BPMN processes on top of the
//!   broker, using the engine in `finales-bpmn`
//! * [`forms`] — web forms and their validation, and [`formgen`], which
//!   makes them from a tenant's spec
//! * [`store`] — the embedded journaled store and [`entities`] kept in it
//! * [`auth`] — passwords and bearer tokens
//! * [`http`] and [`api`] — the HTTP server and its routes
//! * [`app`] — configuration and the shared server state

pub mod access;
pub mod api;
pub mod app;
pub mod assets;
pub mod auth;
pub mod blobs;
pub mod broker;
pub mod entities;
pub mod error;
pub mod extras;
pub mod formgen;
pub mod forms;
pub mod http;
pub mod limitations;
pub mod market;
pub mod nomad;
pub mod process;
pub mod record;
pub mod store;
pub mod templates;
pub mod uploads;

pub use app::{App, Config};
pub use broker::ResultValidation;
pub use error::ApiError;
