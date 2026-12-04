#[path = "assembly/mod.rs"]
pub mod assembly;
#[path = "identity_support/core.rs"]
pub mod identity_fixture;

mod parity {
    mod communication;
    mod communication_fixture;
    mod delivery;
    #[path = "streams/owner_events.rs"]
    mod owner_events;
    mod tickets;
    mod upload;
    mod work_fence;
}
