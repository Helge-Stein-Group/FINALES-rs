//! BPMN 2.0 for finales-rs: reading process models and executing them.
//!
//! * [`model`] parses the BPMN XML that Camunda Modeler (and the modeler in
//!   the finales-rs web UI) writes, and checks it before deployment.
//! * [`engine`] executes a model: a pure state machine over an
//!   [`engine::Instance`], with all side effects delegated to an
//!   [`engine::Host`].
//!
//! # Supported BPMN
//!
//! | Element | Behaviour |
//! |---|---|
//! | None start event | Started by a person or through the API |
//! | Message start event `finales:<quantity>/<method>` | Started by a capability request; the process *provides* that capability |
//! | Message start event (other names) | Started by publishing the message |
//! | User task | A form for a person; `zeebe:formDefinition`, `zeebe:assignmentDefinition` |
//! | Service / send task, job type `finales.request` | A capability request brokered to tenants |
//! | Any element with job type `finales.result` | Posts the result of the provided capability |
//! | Script task (`zeebe:script`) | Evaluates a FEEL expression into a variable |
//! | Call activity | Runs another deployed process |
//! | Exclusive and parallel gateways | Decision, fork and join |
//! | Timer and message catch events, receive task | Wait for a duration, a date or a message |
//! | Timer boundary event | Interrupting or non-interrupting timeout on a waiting activity |
//! | None and terminate end events | End of a path, or of the whole instance |
//! | Multi-instance (parallel, sequential) | On tasks and call activities |
//!
//! Embedded sub-processes, inclusive and event-based gateways, error,
//! signal, escalation and compensation events, DMN business rule tasks and
//! repeating timers are parsed and reported by [`model::ProcessModel::lint`]
//! as unsupported; a model containing them cannot be deployed.

pub mod engine;
pub mod model;

pub use engine::{Engine, EngineError, Host, Instance, InstanceState, Token, TokenState};
pub use model::{Kind, ModelError, Node, Problem, ProcessModel, Severity};
