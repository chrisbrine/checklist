#[path = "assembly/mod.rs"]
pub mod assembly;
#[path = "identity_support/core.rs"]
pub mod identity_fixture;

mod parity {
    mod delivery;
    mod linked_round;
    mod media;
    mod media_records;
    mod review_evidence;
    mod terminal_media;
    mod tickets;
    mod upload;
    #[path = "work_media.rs"]
    mod work;
    mod work_support;
}
