#[path = "assembly/mod.rs"]
pub mod assembly;
#[path = "identity_support/core.rs"]
pub mod identity_fixture;

mod parity {
    mod delivery;
    mod projects;
    mod review_evidence;
    mod tickets;
    mod work;
    mod work_fence;
    mod work_support;
}
