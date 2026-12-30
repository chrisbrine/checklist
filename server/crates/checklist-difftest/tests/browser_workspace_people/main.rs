//! Full PostgreSQL 19 integration suite for CL-905 (CL-865 1A):
//! shared Agents work-view, Received, and Activity timeline reads across
//! browser gateway and `/v1/owner/web`.

#[path = "../browser_support/mod.rs"]
mod browser_support;
pub use browser_support::{fixtures, net, reader, seed};
pub(crate) use checklist_difftest_support::browser::reads as reads;
#[path = "../browser_support/shared_pages.rs"]
mod shared_pages;

mod helpers;
mod seed_people;
mod test_activity;
mod test_agents_work;
mod test_computers;
mod test_paging;
mod test_received;
