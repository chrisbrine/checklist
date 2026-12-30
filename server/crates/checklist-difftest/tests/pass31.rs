//! Pass 31 end-to-end PostgreSQL 19 + MCP integration tests (CL-705, CL-641..CL-645, CL-563, CL-572).

#[path = "pass31/capture_and_search.rs"]
mod capture_and_search;
#[path = "pass31/changes_and_my_work.rs"]
mod changes_and_my_work;
#[path = "pass31/checkpoints_and_resume.rs"]
mod checkpoints_and_resume;
#[path = "pass31/harness.rs"]
mod harness;
pub use checklist_difftest_support::identity as identity_fixture;
#[path = "pass31/my_work_flood.rs"]
mod my_work_flood;
#[path = "pass31/my_work_flood_seed.rs"]
mod my_work_flood_seed;
#[path = "pass31/null_ticket_fields.rs"]
mod null_ticket_fields;
#[path = "pass31/orchestration_recovery.rs"]
mod orchestration_recovery;
#[path = "pass31/orchestration_recovery_bulk.rs"]
mod orchestration_recovery_bulk;
#[path = "pass31/orchestration_remove_generations.rs"]
mod orchestration_remove_generations;
#[path = "pass31/server.rs"]
mod server;
#[path = "pass31/shim_and_worktree.rs"]
mod shim_and_worktree;
