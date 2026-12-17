use checklist_store_core::Error;
use sqlx::{AssertSqlSafe, PgConnection};
use uuid::Uuid;

pub async fn remove_previews(
    db: &mut PgConnection,
    project: &str,
    ids: &[&str],
) -> Result<Vec<Uuid>, Error> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let removed: Vec<Option<Uuid>> = sqlx::query_scalar(
        "DELETE FROM checklist.cleanup_previews WHERE project_id=$1 AND id=ANY($2)
         RETURNING payload_id",
    )
    .bind(project)
    .bind(ids)
    .fetch_all(db)
    .await?;
    if removed.len() != ids.len() {
        return Err(Error::Conflict);
    }
    Ok(removed.into_iter().flatten().collect())
}

/// Called after all owning rows selected for retirement have been removed,
/// while the corpus fence still excludes concurrent payload/reference writes.
pub async fn discard_unowned(db: &mut PgConnection, ids: &[Uuid]) -> Result<(), Error> {
    if ids.is_empty() {
        return Ok(());
    }
    // Include every FK owner, including those in other packages and projects.
    // The parts are children of the body and are removed by its FK cascade.
    let predicate: String = sqlx::query_scalar(
        "SELECT coalesce(string_agg(DISTINCT format(
              ' AND NOT EXISTS (SELECT FROM %I.%I r WHERE r.%I=p.id)',
              n.nspname,c.relname,a.attname),''),'')
         FROM pg_catalog.pg_constraint f
         JOIN pg_catalog.pg_class c ON c.oid=f.conrelid
         JOIN pg_catalog.pg_namespace n ON n.oid=c.relnamespace
         JOIN pg_catalog.pg_attribute a ON (a.attrelid,a.attnum)=(c.oid,f.conkey[1])
         WHERE f.contype='f' AND f.confrelid='checklist.payloads'::regclass
           AND f.conrelid<>'checklist.payload_parts'::regclass",
    )
    .fetch_one(&mut *db)
    .await?;
    sqlx::query(AssertSqlSafe(format!(
        "DELETE FROM checklist.payloads p WHERE p.id=ANY($1){predicate}"
    )))
    .bind(ids)
    .execute(db)
    .await?;
    Ok(())
}

/// The caller has established that these previews are exclusively owned and
/// holds the corpus and project work fences.
pub async fn retire_exclusive_previews(
    db: &mut PgConnection,
    project: &str,
    ids: &[&str],
) -> Result<(), Error> {
    let payloads = remove_previews(db, project, ids).await?;
    discard_unowned(db, &payloads).await
}

#[cfg(test)]
mod sql_variants_tests {
    fn sql_variants() -> [&'static str; 1] {
        [
            "DELETE FROM checklist.payloads p WHERE p.id=ANY($1::uuid[]) \
             AND NOT EXISTS (SELECT FROM checklist.cleanup_previews r WHERE r.payload_id=p.id) \
             AND NOT EXISTS (SELECT FROM checklist.commands r WHERE r.payload_id=p.id) \
             AND NOT EXISTS (SELECT FROM checklist.import_records r WHERE r.payload_id=p.id) \
             AND NOT EXISTS (SELECT FROM checklist.internal_receipts r WHERE r.payload_id=p.id) \
             AND NOT EXISTS (SELECT FROM checklist.manifests r WHERE r.payload_id=p.id) \
             AND NOT EXISTS (SELECT FROM checklist.media_records r WHERE r.payload_id=p.id) \
             AND NOT EXISTS (SELECT FROM checklist.operations r WHERE r.intent_payload_id=p.id) \
             AND NOT EXISTS (SELECT FROM checklist.project_revisions r WHERE r.payload_id=p.id) \
             AND NOT EXISTS (SELECT FROM checklist.query_snapshots r WHERE r.payload_id=p.id) \
             AND NOT EXISTS (SELECT FROM checklist.storage_jobs r WHERE r.legacy_payload_id=p.id) \
             AND NOT EXISTS (SELECT FROM checklist.workflow_records r WHERE r.payload_id=p.id)",
        ]
    }

    #[test]
    fn preview_payloads_sql_variants_non_empty() {
        assert_eq!(sql_variants().len(), 1);
    }
}
