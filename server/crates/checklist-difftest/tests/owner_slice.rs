pub use checklist_difftest_support::identity as identity_fixture;

#[path = "owner_slice/gate.rs"]
mod gate;

#[path = "owner_slice/owner_attempt_policy_parity.rs"]
mod suite_owner_attempt_policy_parity;
#[path = "owner_workspace_binding/mod.rs"]
mod suite_owner_workspace_binding;
#[path = "workspace_projection_parity/mod.rs"]
mod suite_workspace_projection_parity;
