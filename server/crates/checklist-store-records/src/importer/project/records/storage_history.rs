use super::{Record, optional_time};
use crate::importer::{
    Error, Importer, Result,
    bundle::{Line, integer},
    digest_text,
    project::{Page, epic_proof, opt_pg_text, pg_text, receipts::read_metadata, split},
};
use serde_json::json;
use sqlx::PgConnection;

impl Importer {
    pub(super) async fn project_holds(&self, db: &mut PgConnection) -> Result<()> {
        let mut page = Page::new("records/records--storage_hold.ndjson");
        while let Some(lines) = page.next(db).await? {
            for line in lines {
                let record = Record::new(&line)?;
                project_hold(db, &line, &record).await?;
            }
        }
        Ok(())
    }

    pub(super) async fn project_cleanup_previews(&self, db: &mut PgConnection) -> Result<()> {
        let mut page = Page::new("records/records--cleanup_job.ndjson");
        while let Some(lines) = page.next(db).await? {
            for line in lines {
                let record = Record::new(&line)?;
                super::storage::jobs::project_job(db, &record, true).await?;
                epic_proof(db, "record", record.id, record.project, &line, record.body).await?;
            }
        }
        let mut page = Page::new("records/records--cleanup_preview.ndjson");
        while let Some(lines) = page.next(db).await? {
            for line in lines {
                let record = Record::new(&line)?;
                project_cleanup_preview(db, &line, &record).await?;
            }
        }
        Ok(())
    }

    pub(super) async fn project_cleanup_metadata(&self, db: &mut PgConnection) -> Result<()> {
        let projects: Vec<String> =
            sqlx::query_scalar("SELECT id::text FROM checklist.projects ORDER BY id")
                .fetch_all(&mut *db)
                .await?;
        for project in projects {
            let first = first_cleanup_receipt(db, &project).await?;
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
            ).bind(&project).bind(first).bind(planning).bind(passes).execute(&mut *db).await?;
        }
        Ok(())
    }
}

async fn first_cleanup_receipt(db: &mut PgConnection, project: &str) -> Result<Option<String>> {
    let key = format!("ticket-cleanup-first:{project}");
    let Some(value) = read_metadata(db, "ticket-cleanup-first", &key).await? else {
        return Ok(None);
    };
    let id = pg_text(&value)?;
    let scope: Option<Option<String>> =
        sqlx::query_scalar("SELECT project_id::text FROM checklist.storage_jobs WHERE id=$1")
            .bind(id)
            .fetch_optional(&mut *db)
            .await?;
    match scope {
        Some(Some(scope)) if scope == project => Ok(Some(id.into())),
        Some(_) => Err(Error::Unproved("cleanup first receipt scope")),
        None => {
            sqlx::query(
                "INSERT INTO checklist.internal_receipts (id,project_id,family,revision,state,details)
                 VALUES ($1,$2,'legacy_cleanup_first',1,'unresolved',$3)",
            ).bind(key).bind(project).bind(json!({"receipt_id": id})).execute(db).await?;
            Ok(None)
        }
    }
}

async fn project_hold(db: &mut PgConnection, line: &Line, record: &Record<'_>) -> Result<()> {
    let body = record.body;
    let kind = pg_text(&body["kind"])?;
    let attachment = opt_pg_text(&body["attachment_id"])?;
    let owner = opt_pg_text(&body["owner_id"])?.or(opt_pg_text(&body["owner_reference_id"])?);
    let expiry = optional_time(&body["expires_at"])?;
    let state = if kind == "reader" {
        "expired"
    } else {
        body["state"].as_str().unwrap_or("active")
    };
    let active = state == "active";
    let object = held_original(db, record, attachment).await?;
    sqlx::query(
                    "WITH saved AS (
                       INSERT INTO checklist.storage_holds (id,project_id,object_id,attachment_id,revision,
                           owner_reference_id,kind,state,expires_at,details)
                       VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10) RETURNING object_id
                     ) UPDATE checklist.objects o SET hold=true FROM saved
                       WHERE o.id=saved.object_id AND $11",
                ).bind(record.id).bind(record.project).bind(object).bind(attachment).bind(record.revision)
                    .bind(owner).bind(kind).bind(state).bind(expiry).bind(body).bind(active)
                    .execute(&mut *db).await?;
    epic_proof(db, "record", record.id, record.project, line, body).await?;
    Ok(())
}

async fn held_original(
    db: &mut PgConnection,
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
    Ok(sqlx::query_scalar(
        "SELECT r.object_id FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
         WHERE r.ref_kind='attachment' AND r.ref_id=$1 AND r.project_id=$2 AND r.representation='original' AND r.active
           AND ($3::bytea IS NULL OR o.sha256=$3) AND ($4::bigint IS NULL OR o.size=$4)
           AND ($5::text IS NULL OR o.ticket_id=$5)",
    )
    .bind(attachment)
    .bind(record.project)
    .bind(digest.as_ref().map(|sha| &sha[..]))
    .bind(size)
    .bind(opt_pg_text(&body["task_id"])?)
    .fetch_optional(db)
    .await?)
}

async fn project_cleanup_preview(
    db: &mut PgConnection,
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
    let saved = sqlx::query(
                    "INSERT INTO checklist.cleanup_previews (project_id,id,preview_id,task_id,revision,task_revision,
                        settings_revision,plan_fingerprint,created_at,expires_at,applied_job_id,historical,details,payload_id)
                     VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,true,COALESCE($12,'{}'::jsonb),$13)",
                ).bind(record.project).bind(record.id).bind(pg_text(&body["cleanup_preview_id"])?)
                    .bind(pg_text(&body["task_id"])?).bind(record.revision)
                    .bind(integer(&body["task_revision"])?).bind(integer(&body["settings_revision"])?)
                    .bind(pg_text(&body["plan_fingerprint"])?).bind(created).bind(expiry)
                    .bind(applied).bind(inline).bind(payload)
                    .execute(&mut *db).await?;
    if saved.rows_affected() != 1 {
        return Err(Error::Conflict("cleanup preview apply scope"));
    }
    epic_proof(db, "record", record.id, record.project, line, body).await?;
    Ok(())
}

async fn cleanup_preview_job(db: &mut PgConnection, record: &Record<'_>) -> Result<Option<String>> {
    let body = record.body;
    let matches: Vec<String> = sqlx::query_scalar(
        "SELECT j.id::text FROM checklist.storage_jobs j
         CROSS JOIN LATERAL (SELECT COALESCE(
            (SELECT convert_from(string_agg(p.data,''::bytea ORDER BY p.ordinal),'UTF8')::jsonb
             FROM checklist.payload_parts p WHERE p.payload_id=j.legacy_payload_id),
            j.details) AS d) source
         WHERE j.project_id=$1 AND j.task_id=$2 AND j.kind='archive_cleanup'
           AND source.d->>'preview_id'=$3 AND source.d->>'plan_sha256'=$4
           AND source.d->>'task_revision'=$5 AND source.d->>'settings_revision'=$6
         LIMIT 2",
    )
    .bind(record.project)
    .bind(pg_text(&body["task_id"])?)
    .bind(pg_text(&body["cleanup_preview_id"])?)
    .bind(opt_pg_text(&body["cleanup_job_plan_sha256"])?)
    .bind(integer(&body["task_revision"])?.to_string())
    .bind(integer(&body["settings_revision"])?.to_string())
    .fetch_all(db)
    .await?;
    if matches.len() > 1
        || opt_pg_text(&body["applied_job_id"])?
            .is_some_and(|id| matches.first().map(String::as_str) != Some(id))
    {
        return Err(Error::Conflict("cleanup preview apply lineage"));
    }
    Ok(matches.into_iter().next())
}
