//! Scoped identity read, durable receipt, workflow, and host observation composition.

pub use checklist_store_identity_access::activity;

pub mod assembly;
pub mod broker_setup;
mod compatibility_write;
pub mod desktop_observations;
mod human_gate;
pub mod native_handoff;
mod owner_connection;
mod service_identity;

pub use compatibility_write::CompatibilityRequest;
pub use human_gate::ReviewHumanGate;
pub use service_identity::ServiceIdentity;
