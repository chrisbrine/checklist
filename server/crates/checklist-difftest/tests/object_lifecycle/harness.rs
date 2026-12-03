//! Compile the owning route fragment before shared router assembly.

mod admission;
mod gate;
#[path = "../identity/fixtures.rs"]
pub mod identity_fixture;
#[path = "../../../checklist-api/src/object_routes/mod.rs"]
pub mod object_routes;
