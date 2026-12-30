//! CL-639: MCP `task_list`, `triage_list` and `project_list` return compact rows by default.
//! The cases compare them with full rows and named fields, check the published schemas and
//! contract deltas, and measure the bytes on a pinned fixture with long briefs and
//! dependencies.

#[path = "client.rs"]
mod client;
pub(crate) use checklist_difftest_support::identity as fixtures;
pub(crate) use checklist_difftest_support::identity::loopback as loopback;
#[path = "others.rs"]
mod others;
#[path = "seed.rs"]
mod seed;
#[path = "tickets.rs"]
mod tickets;

use client::Case;
use fixtures::{OTHER_PROJECT, PROJECT};
use reqwest::StatusCode;
use serde_json::{Value, json};
