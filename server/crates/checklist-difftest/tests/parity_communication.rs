#[path = "assembly/mod.rs"]
pub mod assembly;
#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

mod parity {
    mod communication;
    mod delivery;
    mod streams;
    mod tickets;
    mod upload;
    mod work_fence;
}
