//! Disposable PostgreSQL 19 + `FakeIssueSource` integration test suite for
//! `checklist-integration-activity` (`CL-750`).

#[path = "activity_suite/changes_and_notes.rs"]
mod changes_and_notes;
#[path = "activity_suite/exclusions_and_routing.rs"]
mod exclusions_and_routing;
#[path = "activity_suite/fake_builders.rs"]
mod fake_builders;
#[path = "activity_suite/fixture.rs"]
mod fixture;
#[path = "activity_suite/sessions.rs"]
mod sessions;
#[path = "activity_suite/snapshot_refresh.rs"]
mod snapshot_refresh;
