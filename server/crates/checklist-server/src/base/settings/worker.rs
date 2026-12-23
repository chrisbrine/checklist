//! The settings of the background worker: scheduled backups and work health notes.

use super::Settings;
use checklist_store_runtime::production::{BackupSchedule, HealthNotes};

impl Settings {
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
    fn work_health_notes_are_off_unless_set() {
        let parse = |toml: &str| {
            let settings = Figment::new().merge(Toml::string(toml));
            settings.extract::<Settings>().unwrap().health_notes()
        };
        assert_eq!(parse(""), HealthNotes::Withheld);
        assert_eq!(parse("work_health_notes = true"), HealthNotes::Sent);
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
