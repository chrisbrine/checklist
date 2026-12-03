//! HTTP response types shared by Checklist routes.

pub mod identity;
pub mod agents;
pub mod desktop_observations;
pub mod host_attestation;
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

pub mod media_authoring;
pub mod media_decisions;
pub mod media_intake;
pub mod authority;
pub mod review;
pub mod communication;
pub mod retention_records;
pub mod activity;
pub mod backup_records;
pub mod project_transfer;

pub mod object_retention;
pub mod object_routes;
pub mod registry;
