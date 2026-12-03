//! Bounded object transfer serving after the dedicated ingress handoff.

mod entry;
pub mod transfer_edge;

pub use entry::run_process;

use checklist_object_operations::backend;

#[cfg(all(test, target_os = "linux"))]
use {checklist_object_operations::versions, checklist_object_recovery::backups};
