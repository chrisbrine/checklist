use super::target::{ReadScalar as _, Target, WriteQuery as _};
use super::{
    Page, opt_pg_text, pg_text,
    receipts::{optional_time, read_metadata},
    split,
};
use crate::importer::{
    Error, Importer, Result,
    bundle::{Bundle, Line, integer},
    digest_text,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

impl Importer {
    pub(super) async fn project_required_metadata(&self, db: &mut PgConnection) -> Result<()> {
        let mut target = Target::Live(db);
        if let Some(source) = singleton(&mut target, "checklist-orchestrator-designation").await? {
            project_designation(&mut target, &source, &self.bundle).await?;
        }
        project_retention(&mut target, self.bundle.incarnation).await?;
        if let Some(source) = singleton(&mut target, "restore_receipt").await? {
            project_restore(&mut target, &source, self.bundle.incarnation).await?;
        }
        Page::new(self.bundle.metadata_path("storage-managed-loss:"))
            .each(db, async |db, row| {
                project_loss_row(&mut Target::Live(db), &row).await
            })
            .await
    }
}

pub(super) async fn check_row(
    db: &mut Target<'_>,
    family: &str,
    row: &Line,
    bundle: &Bundle,
) -> Result<()> {
    let value = &row.body["value"];
    match family {
        "checklist-orchestrator-designation" if value.is_object() => {
            project_designation(db, value, bundle).await
        }
        "restore_receipt" if value.is_object() => {
            project_restore(db, value, bundle.incarnation).await
        }
        "checklist-orchestrator-designation" | "restore_receipt" => {
            Err(Error::Invalid("historical singleton metadata"))
        }
        "backup-retention-settings" | "preupgrade_snapshot" | "backup-protected-history" => {
            project_retention(db, bundle.incarnation).await
        }
        "storage-managed-loss:" => project_loss_row(db, row).await,
        "ticket-cleanup-first:"
        | "ticket-cleanup-planning:"
        | "ticket-cleanup-pass-results:"
        | "ticket-cleanup-backup-seen:" => {
            super::records::check_cleanup_metadata(db, family, row).await
        }
        _ => super::receipts::check_metadata(db, family, row, bundle).await,
    }
}

async fn project_retention(db: &mut Target<'_>, incarnation: Uuid) -> Result<()> {
    let settings = singleton(db, "backup-retention-settings").await?;
    let current = singleton(db, "preupgrade_snapshot").await?;
    let historical =
        read_metadata(db, "backup-protected-history", "backup-protected-history").await?;
    if settings.is_some() || current.is_some() || historical.is_some() {
        project_backup_settings(
            db,
            settings.unwrap_or_default(),
            current,
            historical,
            incarnation,
        )
        .await?;
    }
    Ok(())
}

async fn project_restore(db: &mut Target<'_>, source: &Value, incarnation: Uuid) -> Result<()> {
    if source["format"] != 1
        || source["state"] != "complete"
        || uuid(&source["incarnation"])? != incarnation
        || source["dispatch"] != "quarantined"
    {
        return Err(Error::Invalid("legacy recovery boundary"));
    }
    uuid(&source["command_id"])?;
    digest_text(pg_text(&source["manifest_sha256"])?)?;
    digest_text(pg_text(&source["intent_digest"])?)?;
    let restored =
        optional_time(&source["restored_at"])?.ok_or(Error::Invalid("legacy restore time"))?;
    save_history(
        db,
        "legacy_application_restore",
        incarnation,
        Some(restored),
        opt_pg_text(&source["principal"])?,
        source,
    )
    .await
}

async fn project_backup_settings(
    db: &mut Target<'_>,
    source: Value,
    current: Option<Value>,
    historical: Option<Value>,
    incarnation: Uuid,
) -> Result<()> {
    let newest = source
        .get("newest_count")
        .map(integer)
        .transpose()?
        .unwrap_or(5);
    let daily = source
        .get("daily_days")
        .map(integer)
        .transpose()?
        .unwrap_or(7);
    if !(1..=1000).contains(&newest) || !(0..=366).contains(&daily) {
        return Err(Error::Invalid("legacy backup retention settings"));
    }
    let pins = match source.get("pins") {
        None => Vec::new(),
        Some(Value::Array(pins)) => pins
            .iter()
            .map(|pin| {
                let manifest = pg_text(&pin["manifest_sha256"])?;
                digest_text(manifest)?;
                Ok(json!({"manifest_sha256": manifest}))
            })
            .collect::<Result<Vec<_>>>()?,
        _ => return Err(Error::Invalid("legacy backup pins")),
    };
    let current = current.as_ref().map(upgrade_protection).transpose()?;
    let historical = match historical {
        None => Vec::new(),
        Some(Value::Array(rows)) => rows
            .iter()
            .map(upgrade_protection)
            .collect::<Result<Vec<_>>>()?,
        _ => return Err(Error::Invalid("legacy backup protection history")),
    };
    let history = json!({
        "newest_count": newest, "daily_days": daily, "daily_timezone": "UTC",
        "automatic_prune": source["automatic_prune"], "owner_confirmed": source["owner_confirmed"],
        "owner_confirmation": source["owner_confirmation"], "pins": pins,
        "upgrade_protection": {"current": current, "historical": historical}
    });
    save_history(
        db,
        "legacy_backup_retention",
        incarnation,
        optional_time(&source["owner_confirmation"]["confirmed_at"])?,
        opt_pg_text(&source["owner_confirmation"]["principal"])?,
        &history,
    )
    .await?;
    Ok(())
}

async fn project_designation(db: &mut Target<'_>, source: &Value, bundle: &Bundle) -> Result<()> {
    let revision = integer(&source["revision"])?;
    let grant = uuid(&source["grantID"])?;
    let confirmation = sequence(&source["confirmationSequence"])?;
    let revocation = sequence(&source["lastRevocationSequence"])?;
    if revision < 0
        || grant.is_nil()
        || confirmation
            .into_iter()
            .chain(revocation)
            .any(|n| n > bundle.high_water)
    {
        return Err(Error::Invalid("legacy orchestrator frontier"));
    }
    // The Swift restore fence can retain a designation from an older incarnation.
    // Its history remains attributable and never becomes a current server grant.
    uuid(&source["incarnation"])?;
    let registration = &source["registration"];
    let session = registration.get("sessionID").map(pg_text).transpose()?;
    let home = designation_home(db, registration, session).await?;
    let answer: Option<Value> = sqlx::query_scalar(include_str!(
        "statements/project_designation_select_events.sql"
    ))
    .bind(confirmation)
    .bind(session)
    .bind(revision.to_string())
    .read(db)
    .await?;
    let history = json!({"source_incarnation": source["incarnation"], "home_project_id": home,
        "registration": registration, "owner_answer": answer});
    sqlx::query(
        "INSERT INTO checklist.orchestrator_head (revision,grant_id,confirmation_seq,last_revocation_seq)
         VALUES ($1,$2,$3,$4)",
    ).bind(revision).bind(grant).bind(confirmation).bind(revocation).write(db).await?;
    save_history(
        db,
        "legacy_orchestrator_designation",
        bundle.incarnation,
        None,
        None,
        &history,
    )
    .await?;
    Ok(())
}

async fn project_loss_row(db: &mut Target<'_>, row: &Line) -> Result<()> {
    let key = pg_text(&row.key[0])?;
    let body = &row.body["value"];
    if !key.starts_with("storage-managed-loss:") || !body.is_object() {
        return Err(Error::Invalid("managed loss history"));
    }
    let (inline, payload) = split(db, body).await?;
    sqlx::query(include_str!(
        "statements/project_loss_row_insert_workflow_records.sql"
    ))
    .bind(key)
    .bind(opt_pg_text(&body["project_id"])?)
    .bind(opt_pg_text(&body["task_id"])?)
    .bind(inline)
    .bind(payload)
    .write(db)
    .await?;
    Ok(())
}

async fn designation_home(
    db: &mut Target<'_>,
    registration: &Value,
    session: Option<&str>,
) -> Result<Option<String>> {
    if let Some(project) = registration.get("projectID") {
        Ok(Some(pg_text(project)?.into()))
    } else {
        Ok(sqlx::query_scalar(
            "SELECT details->>'project_id' FROM checklist.sessions
                 WHERE id=$1 AND jsonb_typeof(details->'project_id')='string'",
        )
        .bind(session)
        .read(db)
        .await?)
    }
}

fn upgrade_protection(source: &Value) -> Result<Value> {
    let proof = source
        .as_object()
        .ok_or(Error::Invalid("legacy backup protection receipt"))?;
    if let Some(manifest) = proof.get("manifest_sha256") {
        digest_text(pg_text(manifest)?)?;
    }
    Ok(Value::Object(
        [
            "operation_id",
            "manifest_sha256",
            "source_fingerprint",
            "target_migration_checksum",
            "protected",
            "prepared_online",
        ]
        .into_iter()
        .filter_map(|key| proof.get(key).map(|value| (key.to_owned(), value.clone())))
        .collect(),
    ))
}

async fn save_history(
    db: &mut Target<'_>,
    family: &str,
    incarnation: Uuid,
    at: Option<time::OffsetDateTime>,
    actor: Option<&str>,
    details: &Value,
) -> Result<()> {
    let (inline, payload) = split(db, details).await?;
    sqlx::query(
        "INSERT INTO checklist.workflow_records (id,family,revision,state,created_at,actor,details,payload_id)
         VALUES ($1,$2,1,'historical',$3,$4,COALESCE($5,'{}'::jsonb),$6)",
    )
    .bind(format!("{family}:{incarnation}"))
    .bind(family)
    .bind(at)
    .bind(actor)
    .bind(inline)
    .bind(payload)
    .write(db)
    .await?;
    Ok(())
}

async fn singleton(db: &mut Target<'_>, key: &str) -> Result<Option<Value>> {
    let value = read_metadata(db, key, key).await?;
    if value.as_ref().is_some_and(|v| !v.is_object()) {
        return Err(Error::Invalid("historical singleton metadata"));
    }
    Ok(value)
}

fn uuid(value: &Value) -> Result<Uuid> {
    Uuid::parse_str(pg_text(value)?).map_err(|_| Error::Invalid("legacy metadata UUID"))
}

fn sequence(value: &Value) -> Result<Option<i64>> {
    if value.is_null() {
        return Ok(None);
    }
    let value = integer(value)?;
    if value <= 0 {
        return Err(Error::Invalid("legacy orchestrator event sequence"));
    }
    Ok(Some(value))
}
