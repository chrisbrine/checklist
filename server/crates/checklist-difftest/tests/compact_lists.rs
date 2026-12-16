//! CL-639: MCP `task_list`, `triage_list` and `project_list` return compact rows by default.
//! The cases compare them with full rows and named fields, check the published schemas and
//! contract deltas, and measure the bytes on a pinned fixture with long briefs and
//! dependencies.

#[path = "compact_lists/client.rs"]
mod client;
#[path = "identity/fixtures.rs"]
pub mod fixtures;
#[path = "identity/loopback.rs"]
pub mod loopback;
#[path = "compact_lists/others.rs"]
mod others;
#[path = "compact_lists/seed.rs"]
mod seed;
#[path = "compact_lists/tickets.rs"]
mod tickets;

use client::Case;
use fixtures::{OTHER_PROJECT, PROJECT};
use reqwest::StatusCode;
use serde_json::{Value, json};
