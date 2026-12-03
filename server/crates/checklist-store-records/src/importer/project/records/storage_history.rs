use super::{Record, optional_time};
use crate::importer::{
    Error, Importer, Result,
    bundle::Line,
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

    pub(super) async fn project_job(
        &self,
        db: &mut PgConnection,
        record: &Record<'_>,
    ) -> Result<()> {
        let body = record.body;
        let parent = opt_pg_text(&body["parent_principal"])?;
        let command = opt_pg_text(&body["parent_command_id"])?;
        if parent.is_some() != command.is_some() {
            return Err(Error::Unproved("complete storage command lineage"));
        }
        let source_state = pg_text(&body["state"])?;
        let state = match source_state {
            "complete" | "completed" | "canceled" | "cancelled" | "failed" | "retired"
            | "trash_complete" => source_state,
            _ => "quarantined",
        };
        let (inline, payload) = split(db, body).await?;
        let ticket = opt_pg_text(&body["task_id"])?;
        let cause = opt_pg_text(&body["cause"])?;
        sqlx::query(
            "INSERT INTO checklist.storage_jobs (id,project_id,task_id,cause,revision,kind,state,
                parent_principal,parent_command_id,created_at,updated_at,completed_at,details,legacy_payload_id)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,COALESCE($13,'{}'::jsonb),$14)",
        ).bind(record.id).bind(record.project).bind(ticket).bind(cause).bind(record.revision)
            .bind(pg_text(&body["kind"])?).bind(state).bind(parent).bind(command)
            .bind(optional_time(&body["created_at"])?).bind(optional_time(&body["updated_at"])?)
            .bind(optional_time(&body["completed_at"])?).bind(inline).bind(payload)
            .execute(&mut *db).await?;
        for section in ["items", "objects"] {
            if body[section].is_array() {
                super::storage::insert_items(db, record.id, section, 0, &body[section]).await?;
            }
        }
        Ok(())
    }

    pub(super) async fn project_cleanup_previews(&self, db: &mut PgConnection) -> Result<()> {
        let mut page = Page::new("records/records--cleanup_job.ndjson");
        while let Some(lines) = page.next(db).await? {
            for line in lines {
                let record = Record::new(&line)?;
                self.project_job(db, &record).await?;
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
            let first = read_metadata(
                db,
                "ticket-cleanup-first",
                &format!("ticket-cleanup-first:{project}"),
            )
            .await?;
            let first = first.as_ref().and_then(|value| value.as_str());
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
            let result = sqlx::query(
                "INSERT INTO checklist.project_cleanup_heads (project_id,first_receipt_id,planning,pass_results)
                 SELECT $1,$2,$3,$4 WHERE $2::text IS NULL OR EXISTS (
                    SELECT FROM checklist.storage_jobs WHERE id=$2 AND project_id=$1
                 )",
            ).bind(&project).bind(first).bind(planning).bind(passes).execute(&mut *db).await?;
            if result.rows_affected() != 1 {
                return Err(Error::Unproved("cleanup first receipt scope"));
            }
        }
        Ok(())
    }
}

async fn project_hold(db: &mut PgConnection, line: &Line, record: &Record<'_>) -> Result<()> {
    let body = record.body;
    let kind = pg_text(&body["kind"])?;
    let attachment = opt_pg_text(&body["attachment_id"])?;
    let owner = opt_pg_text(&body["owner_id"])?;
    let expiry = optional_time(&body["expires_at"])?;
    let state = if kind == "reader" {
        "expired"
    } else {
        body["state"].as_str().unwrap_or("active")
    };
    let active = state == "active";
    let object: Option<uuid::Uuid> = if let Some(attachment) = attachment {
        sqlx::query_scalar(
            "SELECT object_id FROM checklist.object_references WHERE ref_kind='attachment'
                         AND ref_id=$1 AND project_id=$2 AND representation='original' AND active",
        )
        .bind(attachment)
        .bind(record.project)
        .fetch_optional(&mut *db)
        .await?
    } else {
        None
    };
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
    let saved = sqlx::query(
                    "INSERT INTO checklist.cleanup_previews (project_id,id,preview_id,task_id,revision,task_revision,
                        settings_revision,plan_fingerprint,created_at,expires_at,applied_job_id,historical,details,payload_id)
                     SELECT $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,true,COALESCE($12,'{}'::jsonb),$13
                     WHERE $11::text IS NULL OR EXISTS (
                       SELECT FROM checklist.storage_jobs WHERE id=$11 AND project_id=$1 AND task_id=$4
                     )",
                ).bind(record.project).bind(record.id).bind(pg_text(&body["cleanup_preview_id"])?)
                    .bind(pg_text(&body["task_id"])?).bind(record.revision)
                    .bind(body["task_revision"].as_i64()).bind(body["settings_revision"].as_i64())
                    .bind(pg_text(&body["plan_fingerprint"])?).bind(created).bind(expiry)
                    .bind(opt_pg_text(&body["applied_job_id"])?).bind(inline).bind(payload)
                    .execute(&mut *db).await?;
    if saved.rows_affected() != 1 {
        return Err(Error::Conflict("cleanup preview apply scope"));
    }
    epic_proof(db, "record", record.id, record.project, line, body).await?;
    Ok(())
}
