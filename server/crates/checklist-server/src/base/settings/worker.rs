//! The settings of the background worker: scheduled backups and work health notes.

use super::Settings;
use checklist_store_runtime::production::{BackupSchedule, HealthNotes};

impl Settings {
    pub(in super::super) fn load_recovery() -> Result<Self, &'static str> {
        let settings = Self::read_config()?;
        settings.validate_recovery()?;
        Ok(settings)
    }

    // Existing installations supply a complete API profile. A private worker
    // can instead use only its admission key and no listener credentials.
    fn validate_recovery(&self) -> Result<(), &'static str> {
        if self.identity_key_file.is_some() || self.cursor_key_file.is_some() {
            return self.validate();
        }
        if self.admission_key_file.is_none()
            || self.server_id.is_none()
            || self.store_incarnation.is_none()
            || self.key_version < 1
            || self.migrate_on_start
            || self.migration_database_url_file.is_some()
            || self.tls_key_file.is_some()
            || self.tls_certificate_file.is_some()
            || self
                .work_dir
                .as_ref()
                .is_none_or(|path| !path.is_absolute())
        {
            return Err("incomplete or overprivileged recovery settings");
        }
        Ok(())
    }

    /// The API server admits a scheduled verified backup at this interval.
    pub(in super::super) fn backup_schedule(&self) -> Result<Option<BackupSchedule>, &'static str> {
        self.backup_interval_hours
            .map(|hours| {
                BackupSchedule::every_hours(hours).ok_or("backup interval must be 1 to 168 hours")
            })
            .transpose()
    }

    pub(in super::super) fn health_notes(&self) -> HealthNotes {
        if self.work_health_notes {
            HealthNotes::Sent
        } else {
            HealthNotes::Withheld
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use figment::{
        Figment,
        providers::{Format, Toml},
    };

    #[test]
    fn isolated_recovery_never_enables_api_or_migration() {
        let mut settings = Settings {
            server_id: Some(uuid::Uuid::new_v4()),
            store_incarnation: Some(uuid::Uuid::new_v4()),
            work_dir: Some("/scratch".into()),
            admission_key_file: Some("/private/admission".into()),
            profile: super::super::Profile::LocalHttp,
            ..Settings::default()
        };
        assert!(settings.validate_recovery().is_ok());
        assert!(settings.validate().is_err());
        settings.migrate_on_start = true;
        assert!(settings.validate_recovery().is_err());
        settings.migrate_on_start = false;
        settings.identity_key_file = Some("/private/identity".into());
        assert!(settings.validate_recovery().is_err());
        settings.cursor_key_file = Some("/private/cursor".into());
        assert!(settings.validate_recovery().is_ok());
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn work_health_notes_are_off_unless_set() {
        let parse = |toml: &str| {
            Figment::new()
                .merge(Toml::string(toml))
                .extract::<Settings>()
                .map(|settings| settings.health_notes())
                .map_err(|error| error.to_string())
        };
        assert_eq!(parse(""), Ok(HealthNotes::Withheld));
        assert_eq!(
            parse("work_health_notes = false"),
            Ok(HealthNotes::Withheld)
        );
        assert_eq!(parse("work_health_notes = true"), Ok(HealthNotes::Sent));
        assert_eq!(
            parse("backup_interval_hours = 1\nwork_health_notes = true"),
            Ok(HealthNotes::Sent)
        );
        assert!(parse("work_health_notes = \"true\"").is_err());
        assert!(parse("work_health_notes = 1").is_err());
    }

    #[test]
    fn backup_interval_is_optional_and_bounded() {
        let parse = |toml: &str| {
            Figment::new()
                .merge(Toml::string(toml))
                .extract::<Settings>()
                .unwrap()
                .backup_schedule()
        };
        assert_eq!(parse(""), Ok(None));
        assert_eq!(
            parse("backup_interval_hours = 24"),
            Ok(BackupSchedule::every_hours(24))
        );
        assert!(parse("backup_interval_hours = 0").is_err());
        assert!(parse("backup_interval_hours = 169").is_err());
    }
}
