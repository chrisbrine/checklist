//! Durable native handoff observation recording.
mod observation;
use checklist_store_native::handoff::check_scope;
pub use checklist_store_native::handoff::observation::{Observation, StartOutcome};
pub use observation::{native_handoff_observe, validate_observation};
