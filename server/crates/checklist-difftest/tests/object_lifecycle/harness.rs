//! Compile the owning route fragment before shared router assembly.

use checklist_api::{base, identity};

mod admission;
mod gate;
#[allow(dead_code)]
#[path = "../identity/fixtures.rs"]
mod identity_fixture;
#[allow(dead_code)]
#[path = "../../../checklist-api/src/object_routes/mod.rs"]
mod object_routes;
