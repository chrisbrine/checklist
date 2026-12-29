//! Integration, fixture and conformance test suite for `checklist-integration-github` (`CL-752`).

#[path = "github_suite/adapter.rs"]
mod adapter;
#[path = "github_suite/adapter_intake.rs"]
mod adapter_intake;
#[path = "github_suite/conformance.rs"]
mod conformance;
#[path = "github_suite/discovery.rs"]
mod discovery;
#[path = "github_suite/fixtures.rs"]
mod fixtures;
#[path = "github_suite/hardening.rs"]
mod hardening;
#[path = "github_suite/server.rs"]
mod server;
#[path = "github_suite/server_issues.rs"]
mod server_issues;
