use super::{Record, optional_time};
use crate::importer::project::sql_json;
use crate::importer::project::target::{ReadScalar as _, Target, WriteQuery as _};
use crate::importer::{
    Error, Importer, Result,
    bundle::{Line, integer},
    digest_text,
    project::{
        Page, epic_proof, opt_pg_text, pg_text,
        receipts::{legacy_expiry, read_metadata},
        split,
    },
};
use serde_json::json;
use sqlx::PgConnection;

impl Importer {
    pub(super) async fn project_holds(&self, db: &mut PgConnection) -> Result<()> {
        Page::new("records/records--storage_hold.ndjson")
            .each(db, async |db, line| {
                project_hold(&mut Target::Live(db), &line, &Record::new(&line)?).await
            })
            .await
    }

    pub(super) async fn project_cleanup_previews(&self, db: &mut PgConnection) -> Result<()> {
        Page::new("records/records--cleanup_job.ndjson")
            .each(db, async |db, line| {
                let record = Record::new(&line)?;
                let mut target = Target::Live(db);
                super::storage::jobs::project_job(&mut target, &record, true).await?;
                epic_proof(
                    &mut target,
                    "record",
                    record.id,
                    record.project,
                    &line,
                    record.body,
                )
                .await
            })
            .await?;
        Page::new("records/records--cleanup_preview.ndjson")
            .each(db, async |db, line| {
                project_cleanup_preview(&mut Target::Live(db), &line, &Record::new(&line)?).await
            })
            .await
    }

    pub(super) async fn project_cleanup_metadata(&self, db: &mut PgConnection) -> Result<()> {
        let projects: Vec<String> =
            sqlx::query_scalar("SELECT id::text FROM checklist.projects ORDER BY id")
                .fetch_all(&mut *db)
                .await?;
        for project in projects {
            project_cleanup_head(&mut Target::Live(db), &project).await?;
        }
        Ok(())
    }
}

pub(in crate::importer::project) async fn check_metadata(
    db: &mut Target<'_>,
    family: &str,
    row: &Line,
) -> Result<()> {
    match family {
        "ticket-cleanup-first:" | "ticket-cleanup-planning:" | "ticket-cleanup-pass-results:" => {
            let key = pg_text(&row.key[0])?;
            let project = key
                .strip_prefix(family)
                .ok_or(Error::Invalid("cleanup metadata key"))?;
            project_cleanup_head(db, project).await
        }
        "ticket-cleanup-backup-seen:" => integer(&row.body["value"]).map(|_| ()),
        _ => Ok(()),
    }
}

async fn project_cleanup_head(db: &mut Target<'_>, project: &str) -> Result<()> {
    let first = first_cleanup_receipt(db, project).await?;
    let planning = read_metadata(
        db,
        "ticket-cleanup-planning",
        &format!("ticket-cleanup-planning:{project}"),
    )
    .await?
    .unwrap_or_else(|| json!({}));
    let passes = read_metadata(
        db,
        "ticket-cleanup-pass-results",
        &format!("ticket-cleanup-pass-results:{project}"),
    )
    .await?
    .unwrap_or_else(|| json!([]));
    sqlx::query(
        "INSERT INTO checklist.project_cleanup_heads (project_id,first_receipt_id,planning,pass_results)
         VALUES ($1,$2,$3,$4)",
    ).bind(project).bind(first).bind(sql_json(&planning)).bind(sql_json(&passes)).write(db).await?;
    Ok(())
}

async fn first_cleanup_receipt(db: &mut Target<'_>, project: &str) -> Result<Option<String>> {
    let key = format!("ticket-cleanup-first:{project}");
    let Some(value) = read_metadata(db, "ticket-cleanup-first", &key).await? else {
        return Ok(None);
    };
    let id = pg_text(&value)?;
    let scope: Option<Option<String>> =
        sqlx::query_scalar("SELECT project_id::text FROM checklist.storage_jobs WHERE id=$1")
            .bind(id)
            .read(db)
            .await?;
    match scope {
        Some(Some(scope)) if scope == project => Ok(Some(id.into())),
        Some(_) => Err(Error::Unproved("cleanup first receipt scope")),
        None => {
            sqlx::query(
                "INSERT INTO checklist.internal_receipts (id,project_id,family,revision,state,details)
                 VALUES ($1,$2,'legacy_cleanup_first',1,'unresolved',$3)",
            ).bind(key).bind(project).bind(sql_json(&json!({"receipt_id": id}))).write(db).await?;
            Ok(None)
        }
    }
}

pub(super) async fn project_hold(
    db: &mut Target<'_>,
    line: &Line,
    record: &Record<'_>,
) -> Result<()> {
    let body = record.body;
    let kind = pg_text(&body["kind"])?;
    let attachment = opt_pg_text(&body["attachment_id"])?;
    let owner = opt_pg_text(&body["owner_id"])?.or(opt_pg_text(&body["owner_reference_id"])?);
    let expiry = legacy_expiry(&body["expires_at"])?;
    let state = if kind == "reader" {
        "expired"
    } else {
        body["state"].as_str().unwrap_or("active")
    };
    let active = state == "active";
    let object = held_original(db, record, attachment).await?;
    sqlx::query(include_str!("statements/project_hold_with.sql"))
        .bind(record.id)
        .bind(record.project)
        .bind(object)
        .bind(attachment)
        .bind(record.revision)
        .bind(owner)
        .bind(kind)
        .bind(state)
        .bind(expiry)
        .bind(sql_json(body))
        .bind(active)
        .write(db)
        .await?;
    epic_proof(db, "record", record.id, record.project, line, body).await?;
    Ok(())
}

async fn held_original(
    db: &mut Target<'_>,
    record: &Record<'_>,
    attachment: Option<&str>,
) -> Result<Option<uuid::Uuid>> {
    let Some(attachment) = attachment else {
        return Ok(None);
    };
    let body = record.body;
    let digest = opt_pg_text(&body["sha256"])?.map(digest_text).transpose()?;
    let size = (!body["size"].is_null())
        .then(|| integer(&body["size"]))
        .transpose()?;
    sqlx::query_scalar(include_str!(
        "statements/held_original_select_object_references.sql"
    ))
    .bind(attachment)
    .bind(record.project)
    .bind(digest.as_ref().map(|sha| &sha[..]))
    .bind(size)
    .bind(opt_pg_text(&body["task_id"])?)
    .read(db)
    .await
}

pub(super) async fn project_cleanup_preview(
    db: &mut Target<'_>,
    line: &Line,
    record: &Record<'_>,
) -> Result<()> {
    let body = record.body;
    let (inline, payload) = split(db, body).await?;
    let created = optional_time(&body["created_at"])?;
    let expiry = optional_time(&body["expires_at"])?;
    let expiry = created.map(|created| {
        let cap = created + time::Duration::days(1);
        expiry.map_or(cap, |expires| expires.min(cap))
    });
    let applied = cleanup_preview_job(db, record).await?;
    let saved = sqlx::query(include_str!(
        "statements/project_cleanup_preview_insert.sql"
    ))
    .bind(record.project)
    .bind(record.id)
    .bind(pg_text(&body["cleanup_preview_id"])?)
    .bind(pg_text(&body["task_id"])?)
    .bind(record.revision)
    .bind(integer(&body["task_revision"])?)
    .bind(integer(&body["settings_revision"])?)
    .bind(pg_text(&body["plan_fingerprint"])?)
    .bind(created)
    .bind(expiry)
    .bind(applied)
    .bind(inline)
    .bind(payload)
    .write(db)
    .await?;
    if saved != 1 {
        return Err(Error::Conflict("cleanup preview apply scope"));
    }
    epic_proof(db, "record", record.id, record.project, line, body).await?;
    Ok(())
}

async fn cleanup_preview_job(db: &mut Target<'_>, record: &Record<'_>) -> Result<Option<String>> {
    let body = record.body;
    let matches: Vec<String> = sqlx::query_scalar(include_str!(
        "statements/cleanup_preview_job_select_storage_jobs.sql"
    ))
    .bind(record.project)
    .bind(pg_text(&body["task_id"])?)
    .bind(pg_text(&body["cleanup_preview_id"])?)
    .bind(opt_pg_text(&body["cleanup_job_plan_sha256"])?)
    .bind(integer(&body["task_revision"])?.to_string())
    .bind(integer(&body["settings_revision"])?.to_string())
    .read_all(db)
    .await?;
    let applied = opt_pg_text(&body["applied_job_id"])?;
    if matches.len() > 1
        || db.live().is_some()
            && applied.is_some_and(|id| matches.first().map(String::as_str) != Some(id))
    {
        return Err(Error::Conflict("cleanup preview apply lineage"));
    }
    Ok(matches.into_iter().next())
}
