//! Durable native handoff observation recording.
mod observation;
use checklist_store_native::handoff::check_scope;
pub use checklist_store_native::handoff::observation::{Observation, StartOutcome};
pub use observation::{native_handoff_observe, validate_observation};

pub const START: &str = "codex_thread_start";
pub const ATTACH: &str = "session_attach_task";
pub const PREPARE: &str = "task_handoff_prepare";
pub const WORKER_COMMANDS: &[&str] = &[START, ATTACH];
