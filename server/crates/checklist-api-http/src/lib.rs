//! HTTP response types shared by Checklist routes.

pub mod agents;
pub mod desktop_observations;
pub use checklist_api_identity::{browser, browser_media, host_attestation};

pub mod identity {
    pub use checklist_api_identity::identity::{
        ProjectResponse, StrictJson, owner_headers, post_paths, router,
    };
    pub(crate) use checklist_api_identity::identity::{bearer, field};
}
pub mod native_handoff;
pub mod owner_inbox;
pub mod owner_settings_slice;
pub mod source_capture;

pub mod base;

pub mod health {
    use serde::Serialize;

    #[derive(Serialize)]
    #[serde(tag = "status", rename_all = "snake_case")]
    pub enum Health {
        Ok,
        Unavailable { reason: &'static str },
    }

    impl Health {
        pub fn is_ok(&self) -> bool {
            matches!(self, Self::Ok)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::health::Health;

    #[test]
    fn only_ok_is_healthy() {
        assert!(Health::Ok.is_ok());
        assert!(!Health::Unavailable { reason: "database" }.is_ok());
    }
}

pub mod projects;
pub mod tickets;

pub mod triages;

pub mod activity;
pub mod authority;
pub mod backup_records;
pub mod communication;
pub mod media_authoring;
pub mod media_decisions;
pub mod media_intake;
pub mod project_transfer;
pub mod retention_records;
pub mod review;

pub use checklist_api_objects::{object_retention, object_routes};
pub use checklist_store_native::upload_reconcile;
