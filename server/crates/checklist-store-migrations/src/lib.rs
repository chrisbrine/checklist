//! Embedded forward PostgreSQL migration ledger for Checklist.

use sqlx::migrate::Migrator;
use std::sync::LazyLock;

static MIGRATIONS: LazyLock<Migrator> = LazyLock::new(build_migrator);

fn build_migrator() -> Migrator {
    let migrator = sqlx::migrate!("../checklist-store-core/migrations");
    checklist_store_core::configure_migrator(migrator)
}

/// Embedded forward PostgreSQL migrations configured for `public._sqlx_migrations`.
pub fn migrator() -> &'static Migrator {
    &MIGRATIONS
}

#[cfg(test)]
mod tests {
    use super::migrator;
    use ring::digest::{SHA384, digest};
    use std::{fs, path::Path};

    fn disk_migrations() -> Vec<(i64, String, String, Vec<u8>)> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../checklist-store-core/migrations");
        let mut entries: Vec<_> = fs::read_dir(&dir)
            .expect("read migrations directory")
            .map(|item| item.expect("migration entry").path())
            .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("sql"))
            .map(|path| parse_migration_file(&path))
            .collect();
        entries.sort_by_key(|(version, ..)| *version);
        entries
    }

    fn parse_migration_file(path: &Path) -> (i64, String, String, Vec<u8>) {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .expect("UTF-8 migration filename");
        let (raw_version, raw_description) = stem.split_once('_').expect("version_description");
        let version: i64 = raw_version.parse().expect("numeric migration version");
        let description = raw_description.replace('_', " ");
        let sql = fs::read_to_string(path).expect("read migration SQL");
        let checksum = digest(&SHA384, sql.as_bytes()).as_ref().to_vec();
        (version, description, sql, checksum)
    }

    #[test]
    fn embedded_migrations_match_disk_ledger_exactly() {
        let on_disk = disk_migrations();
        let embedded: Vec<_> = migrator().iter().collect();
        assert!(!embedded.is_empty(), "embedded migration ledger is empty");
        assert_eq!(embedded.len(), on_disk.len(), "migration count mismatch");
        for pair in embedded.windows(2) {
            assert!(
                pair[0].version < pair[1].version,
                "migrations not strictly ordered: {} vs {}",
                pair[0].version,
                pair[1].version
            );
        }
        for (actual, (version, description, sql, checksum)) in embedded.iter().zip(on_disk) {
            assert!(!actual.migration_type.is_down_migration());
            assert_eq!(actual.version, version);
            assert_eq!(actual.description.as_ref(), description);
            assert_eq!(actual.sql.as_str(), sql);
            assert_eq!(actual.checksum.as_ref(), checksum.as_slice());
        }
    }
}
