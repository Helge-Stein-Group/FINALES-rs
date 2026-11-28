//! The tenant side of FINALES.
//!
//! A *tenant* is anything that asks for quantities or provides them: an
//! instrument, a simulation, an optimiser, a person. This crate is the Rust
//! counterpart of the reference tenant in FINALES2 (`tenants/`):
//!
//! * [`Client`] signs in and exchanges JSON with the server.
//! * [`Tenant`] is the loop every providing tenant runs: look at the
//!   pending requests, reserve one this tenant can serve, run the method,
//!   post the result.
//! * [`limits`] decides whether a request is within a tenant's limitations.
//! * [`sim`] holds simulated lab tenants for trying things out without a
//!   lab.
//!
//! It works against a finales-rs server and, because it only uses the
//! FINALES2 routes, against the original Python server as well (plain HTTP
//! only; see [`client`]).
//!
//! ```no_run
//! use finales_core::{obj, Json};
//! use finales_tenant::{Client, Tenant};
//!
//! let client = Client::new("http://localhost:13371", "rheometer", "secret-password").unwrap();
//! let mut tenant = Tenant::new("Rheometer", client).method(
//!     "viscosity",
//!     "rolling_ball",
//!     Json::Arr(vec![obj! { "temperature" => vec![obj! { "min" => 283.15, "max" => 333.15 }] }]),
//!     |request| {
//!         let temperature = request.parameters["temperature"].as_f64().unwrap_or(298.15);
//!         // ... drive the instrument ...
//!         Ok(obj! { "values" => vec![1.92], "temperature" => temperature })
//!     },
//! );
//! // Hand `tenant.registration()` to the server administrator, then:
//! tenant.tenant_uuid = "the id the administrator returned".into();
//! tenant.run();
//! ```

pub mod client;
pub mod lab;
pub mod limits;
pub mod sim;
pub mod tenant;

pub use client::{Client, ClientError};
pub use tenant::{PendingRequest, Quote, Tenant};
