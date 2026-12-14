//! Checklist domain rules and types.

pub use checklist_wire::{browser_media, browser_selector, browser_write, json_input, protocol};

#[cfg(feature = "native")]
pub mod catalog_rules;
#[cfg(feature = "native")]
pub mod error_recovery;
#[cfg(feature = "native")]
pub mod identity;
#[cfg(feature = "native")]
pub mod owner_settings_slice;

#[cfg(feature = "native")]
mod revision {
    /// The initial revision of a newly created record.
    pub(crate) const INITIAL: u64 = 1;
}

#[cfg(all(test, feature = "native"))]
mod tests {
    #[test]
    fn revisions_start_at_one() {
        assert_eq!(super::revision::INITIAL, 1);
    }
}

#[cfg(feature = "native")]
pub mod projects;
#[cfg(feature = "native")]
pub mod tickets;

#[cfg(feature = "native")]
pub mod media_authoring;
#[cfg(feature = "native")]
pub mod media_decisions;
#[cfg(feature = "native")]
pub mod media_intake;

#[cfg(feature = "native")]
pub mod activity;
#[cfg(feature = "native")]
pub mod authority;
#[cfg(feature = "native")]
pub mod backup_records;
#[cfg(feature = "native")]
pub mod communication;
#[cfg(feature = "native")]
pub mod project_transfer;
#[cfg(feature = "native")]
pub mod retention_records;
#[cfg(feature = "native")]
pub mod review;
#[cfg(feature = "native")]
pub mod source_instructions;
#[cfg(feature = "native")]
pub mod triages;
