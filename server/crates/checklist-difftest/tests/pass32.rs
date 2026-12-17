//! Pass 32 end-to-end PostgreSQL 19 + MCP integration tests (CL-646, CL-647, CL-648, CL-440, CL-649, CL-650).

#[path = "pass32/harness.rs"]
mod harness;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "pass32/inbox_and_pointers.rs"]
mod inbox_and_pointers;
#[path = "pass32/inbox_pagination.rs"]
mod inbox_pagination;
#[path = "pass32/preview_and_timeline.rs"]
mod preview_and_timeline;
#[path = "pass32/semantics_and_replies.rs"]
mod semantics_and_replies;
#[path = "pass32/server.rs"]
mod server;
