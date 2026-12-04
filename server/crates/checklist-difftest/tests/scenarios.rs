#[path = "assembly/mod.rs"]
pub mod assembly;
#[path = "identity_support/core.rs"]
pub mod identity_fixture;
#[path = "parity/linked_round.rs"]
mod linked_round;
#[path = "parity/review_evidence.rs"]
mod review_evidence;
#[path = "parity/tickets.rs"]
mod tickets;
#[path = "parity/upload.rs"]
mod upload;
#[path = "parity/work_support.rs"]
mod work_support;

#[path = "scenarios/s1.rs"]
mod s1;
#[path = "scenarios/s2.rs"]
mod s2;
#[path = "scenarios/s3.rs"]
mod s3;
#[path = "scenarios/s4.rs"]
mod s4;
#[path = "scenarios/steps.rs"]
mod steps;

#[path = "object_retention/backup_identity.rs"]
mod backup_identity;
#[path = "scenario_support/backup_paths.rs"]
mod backup_paths;
#[path = "parity/storage/worker.rs"]
mod worker;
use upload::{app_transfer, operation_result, wait_for_transfer_end};

#[path = "scenarios/s5.rs"]
mod s5;

#[path = "scenario_support/desktop_broker.rs"]
mod desktop_broker;
