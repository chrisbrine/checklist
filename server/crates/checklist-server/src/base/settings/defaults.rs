use super::{Profile, Settings};

impl Default for Settings {
    fn default() -> Self {
        Self {
            profile: Profile::Tls,
            listen_addr: ([127, 0, 0, 1], 8080).into(),
            operator_listen_addr: ([127, 0, 0, 1], 8081).into(),
            web_gateway_peer: None,
            web_server_addr: None,
            browser_admin_socket: None,
            browser_m4_enabled: false,
            browser_web_origin: "https://checklist-web.nalgrove.home.arpa:8444".into(),
            authority: None,
            tls_certificate_file: None,
            tls_key_file: None,
            database_url_file: None,
            migration_database_url_file: None,
            database_ca_file: None,
            s3_endpoint: None,
            s3_ca_file: None,
            s3_bucket: "checklist-managed".into(),
            s3_region: "us-east-1".into(),
            s3_access_key_file: None,
            s3_secret_key_file: None,
            private_compose_dependencies: false,
            migrate_on_start: false,
            origin: None,
            server_id: None,
            store_incarnation: None,
            identity_key_file: None,
            admission_key_file: None,
            cursor_key_file: None,
            key_version: 1,
            work_dir: None,
            t3_origin: None,
            transfer_origin: None,
            transfer_profile_sha256: None,
            transfer_qualification_file: None,
            s3_export_bucket: "checklist-exports".into(),
            backup_root: None,
            backup_age_identity_file: None,
            backup_pg_dump: None,
            backup_pg_service_file: None,
            backup_wal_state_dir: None,
            backup_interval_hours: None,
            work_health_notes: false,
            jemalloc_profiling: false,
            jemalloc_profile_dir: None,
        }
    }
}

impl Settings {
    pub(in crate::base) fn validate_profiling(&self) -> Result<(), &'static str> {
        let bad = self
            .jemalloc_profile_dir
            .as_ref()
            .is_some_and(|p| !p.is_absolute());
        (!bad)
            .then_some(())
            .ok_or("jemalloc profile directory must be absolute")
    }
}
