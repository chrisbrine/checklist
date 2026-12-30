//! Pass 32 end-to-end PostgreSQL 19 + MCP integration tests (CL-646, CL-647, CL-648, CL-440, CL-649, CL-650).

#[path = "harness.rs"]
mod harness;
pub(crate) use checklist_difftest_support::identity as identity_fixture;
#[path = "inbox_and_pointers.rs"]
mod inbox_and_pointers;
#[path = "inbox_pagination.rs"]
mod inbox_pagination;
#[path = "preview_and_timeline.rs"]
mod preview_and_timeline;
#[path = "semantics_and_replies.rs"]
mod semantics_and_replies;
mod server {
    pub(crate) use checklist_difftest_support::https::start_minimal_https as start;
}
