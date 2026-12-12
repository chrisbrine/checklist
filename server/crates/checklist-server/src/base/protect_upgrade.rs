use super::{dependencies, settings::Settings};
use checklist_store_core::{
    Error as StoreError, Identity, Lane, PoolBeginMetrics, begin_shared, check_identity,
};
use checklist_store_runtime::backup_records::protect_upgrade;
use serde_json::Value;
use sqlx::PgPool;
use std::{error::Error, ffi::OsStr, io::Write};
use uuid::Uuid;

const DURABLE_STORAGE_SQL: &str = "
SELECT current_setting('server_encoding') = 'UTF8'
   AND current_setting('fsync') = 'on'
   AND current_setting('full_page_writes') = 'on'
";

/// Mark a verified, complete, published backup generation with `upgrade_protection = 'prepared'`
/// on the pinned writable installation without starting a network listener.
pub async fn protect_upgrade_backup(backup_id: &OsStr) -> Result<(), Box<dyn Error>> {
    let backup_id = parse_backup_id(backup_id)?;
    let settings = Settings::load()?;
    let (Some(server_id), Some(incarnation)) = (
        settings.server_id.filter(|id| !id.is_nil()),
        settings.store_incarnation.filter(|id| !id.is_nil()),
    ) else {
        return Err(
            "upgrade backup protection requires pinned server_id and store_incarnation".into(),
        );
    };
    let pool = dependencies::database(&settings).await?;
    let receipt = apply(&pool, server_id, incarnation, backup_id).await?;
    let mut output = std::io::stdout().lock();
    writeln!(output, "{receipt}")?;
    Ok(output.flush()?)
}

fn parse_backup_id(raw: &OsStr) -> Result<&str, &'static str> {
    let id = raw
        .to_str()
        .ok_or("invalid backup_id for upgrade protection")?;
    let valid = Uuid::parse_str(id)
        .ok()
        .is_some_and(|parsed| !parsed.is_nil() && parsed.to_string() == id);
    if valid {
        Ok(id)
    } else {
        Err("invalid backup_id for upgrade protection")
    }
}

#[cfg(feature = "difftest-fixture")]
pub async fn protect_upgrade_backup_for_fixture(
    pool: &PgPool,
    server_id: Uuid,
    incarnation: Uuid,
    backup_id: &str,
) -> Result<Value, Box<dyn Error>> {
    let backup_id = parse_backup_id(OsStr::new(backup_id))?;
    apply(pool, server_id, incarnation, backup_id).await
}

fn map_protect_error(error: StoreError) -> Box<dyn Error> {
    match error {
        StoreError::NotFound => "backup generation is not eligible for upgrade protection".into(),
        StoreError::InvalidInput => "invalid backup_id for upgrade protection".into(),
        StoreError::ContinuityUnproved | StoreError::Fenced => {
            "upgrade protection requires the pinned writable installation".into()
        }
        StoreError::Database(Some(sqlstate)) => format!(
            "upgrade protection database operation failed (SQLSTATE {})",
            sqlstate.as_str()
        )
        .into(),
        other => format!("upgrade protection operation failed ({})", other.code()).into(),
    }
}

pub(crate) async fn apply(
    pool: &PgPool,
    server_id: Uuid,
    incarnation: Uuid,
    backup_id: &str,
) -> Result<Value, Box<dyn Error>> {
    let metrics = PoolBeginMetrics::default();
    let mut tx = begin_shared(pool, false, &metrics)
        .await
        .map_err(map_protect_error)?;
    sqlx::query("SET LOCAL synchronous_commit = on")
        .execute(&mut *tx)
        .await
        .map_err(|_| "could not require durable upgrade protection commit")?;
    let durable: bool = sqlx::query_scalar(DURABLE_STORAGE_SQL)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| "could not verify durable PostgreSQL storage settings")?;
    if !durable {
        return Err("upgrade protection requires UTF8, fsync=on, and full_page_writes=on".into());
    }
    check_identity(
        &mut tx,
        Identity {
            server_id,
            incarnation,
        },
        Some(Lane::Write),
    )
    .await
    .map_err(map_protect_error)?;
    let receipt = protect_upgrade(&mut tx, backup_id)
        .await
        .map_err(map_protect_error)?;
    tx.commit()
        .await
        .map_err(|_| "could not confirm upgrade protection commit")?;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::{map_protect_error, parse_backup_id};
    use checklist_store_core::Error as StoreError;
    use std::ffi::OsStr;

    #[test]
    fn parse_backup_id_accepts_canonical_non_nil_uuid_only() {
        let ok = "b93c9bfa-b762-4141-a9a9-488bc8f49d27";
        assert_eq!(parse_backup_id(OsStr::new(ok)), Ok(ok));
        for bad in [
            "",
            "00000000-0000-0000-0000-000000000000",
            "B93C9BFA-B762-4141-A9A9-488BC8F49D27",
            " b93c9bfa-b762-4141-a9a9-488bc8f49d27",
            "not-a-uuid",
        ] {
            assert!(parse_backup_id(OsStr::new(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn error_mapping_distinguishes_ineligible_from_operational_errors() {
        let ineligible = map_protect_error(StoreError::NotFound).to_string();
        assert!(ineligible.contains("not eligible"), "{ineligible}");
        let db = map_protect_error(StoreError::Database(None)).to_string();
        assert!(!db.contains("not eligible"), "{db}");
    }
}
