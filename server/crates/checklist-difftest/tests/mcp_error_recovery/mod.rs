//! End-to-end MCP error-recovery and write-outcome contract tests (CL-636).

#[path = "harness.rs"]
mod harness;
pub(crate) use checklist_difftest_support::identity as identity_fixture;
#[path = "receipts_and_ops.rs"]
mod receipts_and_ops;
#[path = "scope_and_claims.rs"]
mod scope_and_claims;
