//! Checklist domain rules and types.

pub mod catalog_rules;
pub mod identity;
pub mod json_input;
pub mod owner_settings_slice;

#[cfg(any(test, feature = "difftest-fixture"))]
mod revision {
    /// The initial revision of a newly created record.
    pub(crate) const INITIAL: u64 = 1;
}

#[cfg(test)]
mod tests {
    #[test]
    fn revisions_start_at_one() {
        assert_eq!(super::revision::INITIAL, 1);
    }
}

pub mod projects;
pub mod tickets;

pub mod media_authoring;
pub mod media_decisions;
pub mod media_intake;

pub mod activity;
pub mod authority;
pub mod backup_records;
pub mod communication;
pub mod project_transfer;
pub mod retention_records;
pub mod review;
pub mod triages;
