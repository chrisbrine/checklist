//! Checklist domain rules and types.

pub mod identity;
pub mod owner_settings_slice;

pub mod revision {
    /// The initial revision of a newly created record.
    pub const INITIAL: u64 = 1;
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

pub mod triages;
pub mod authority;
pub mod review;
pub mod communication;
pub mod retention_records;
pub mod activity;
pub mod backup_records;
pub mod project_transfer;
