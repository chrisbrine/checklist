//! End-to-end MCP error-recovery and write-outcome contract tests (CL-636).

#[path = "mcp_error_recovery/harness.rs"]
mod harness;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "mcp_error_recovery/receipts_and_ops.rs"]
mod receipts_and_ops;
#[path = "mcp_error_recovery/scope_and_claims.rs"]
mod scope_and_claims;
