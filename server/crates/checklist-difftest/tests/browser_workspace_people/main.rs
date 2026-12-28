//! Full PostgreSQL 19 integration suite for CL-905 (CL-865 1A):
//! shared Agents work-view, Received, and Activity timeline reads across
//! browser gateway and `/v1/owner/web`.

#[path = "../identity_support/agent.rs"]
pub mod fixtures;
#[path = "../browser_reader/net.rs"]
pub mod net;
#[path = "../browser_reader/reader.rs"]
pub mod reader;
#[path = "../browser_reader/seed.rs"]
pub mod seed;

use fixtures::Fixture;
use reader::{LOGIN, ORIGIN, Reader};

mod helpers;
mod seed_people;
mod test_activity;
mod test_agents_work;
mod test_computers;
mod test_paging;
mod test_received;
