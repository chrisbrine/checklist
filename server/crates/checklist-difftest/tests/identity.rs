#[path = "identity/bounds.rs"]
mod bounds;
pub use checklist_difftest_support::identity as fixtures;
#[path = "identity/gates.rs"]
mod gates;
#[path = "identity/pending_notes.rs"]
mod pending_notes;
#[path = "identity/review_adversarial.rs"]
mod review_adversarial;
#[path = "identity/review_fixes.rs"]
mod review_fixes;
#[path = "identity/routes.rs"]
mod routes;

#[path = "automatic_machine_host/mod.rs"]
mod suite_automatic_machine_host;
#[path = "existing_machine_grants/mod.rs"]
mod suite_existing_machine_grants;
#[path = "existing_machine_host/mod.rs"]
mod suite_existing_machine_host;
#[path = "physical_host_enrollment/entry.rs"]
mod suite_physical_host_enrollment;
#[path = "identity/proof_fix8_machine_fence.rs"]
mod suite_proof_fix8_machine_fence;
