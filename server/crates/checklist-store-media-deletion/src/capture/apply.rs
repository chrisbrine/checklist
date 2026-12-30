use super::{Attachment, Family, Fault, Record};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(crate) async fn apply_attachments(
    db: &mut PgConnection,
    project: &str,
    round: &str,
    attachments: &[Attachment],
) -> Result<Vec<(usize, Value)>, Fault> {
    let mut kept = Vec::new();
    for (index, attachment) in attachments.iter().enumerate() {
        if attachment.borrowed {
            continue;
        }
        if let (Some(task), Some(key)) = (&attachment.task_id, &attachment.task_key) {
            detach(db, project, round, attachment, task).await?;
            kept.push((
                index,
                json!({"attachment_id":attachment.id,"task_id":task,"task_key":key,
                "status":"kept","reason":"kept_with_ticket"}),
            ));
            continue;
        }
        if remove_attachment(db, project, attachment).await? != 1 {
            return Err(changed("attachment", &attachment.id));
        }
        if let (Some(id), Some(witness)) = (&attachment.reciprocal, &attachment.reciprocal_witness) {
            erase_job(db, project, id, witness, "attachment_import").await?;
        }
    }
    Ok(kept)
}

async fn detach(
    db: &mut PgConnection,
    project: &str,
    round: &str,
    attachment: &Attachment,
    task: &str,
) -> Result<(), Fault> {
    let found: bool = sqlx::query_scalar(
        "WITH target AS MATERIALIZED (
            SELECT id,details,
                COALESCE(details->>'attachment_owner_id'=$5,false) AS detach_owner,
                COALESCE(details->>'storage_job_id'=$7,false) AS detach_import,
                COALESCE(details->>'media_cleanup_round_id'=$3,false) AS detach_marker
            FROM checklist.attachments a0 WHERE project_id=$1 AND id=$2 AND task_id=$4
                AND EXISTS (SELECT FROM checklist.tickets t JOIN checklist.statuses s
                    ON (s.project_id,s.id)=(t.project_id,t.status_id)
                    WHERE (t.project_id,t.id)=(a0.project_id,a0.task_id) AND s.category IN ('done','canceled'))
            FOR UPDATE
         ), edited AS (
            UPDATE checklist.attachments a SET revision=a.revision+1,
                details=(target.details - ARRAY_REMOVE(ARRAY[
                    CASE WHEN detach_owner THEN 'attachment_owner_id' END,
                    CASE WHEN detach_owner THEN 'attachment_owner_kind' END,
                    CASE WHEN detach_import THEN 'storage_job_id' END,
                    CASE WHEN detach_marker THEN 'media_cleanup_round_id' END],NULL))
                  || CASE WHEN detach_owner OR detach_import OR NOT target.details ? 'media_capture_history'
                          THEN jsonb_build_object('media_capture_history',jsonb_strip_nulls(jsonb_build_object(
                              'format',1,'state','round_deleted','round_id',$3::text,
                              'owner_id',CASE WHEN detach_owner AND $6::text IS NOT NULL THEN $5::text END,
                              'owner_kind',CASE WHEN detach_owner THEN $6::text END,
                              'import_job_id',CASE WHEN detach_import THEN $7::text END)))
                          ELSE '{}'::jsonb END
            FROM target WHERE a.project_id=$1 AND a.id=target.id
                AND (detach_owner OR detach_import OR detach_marker OR NOT target.details ? 'media_capture_history')
         ) SELECT EXISTS(SELECT FROM target)",
    )
    .bind(project)
    .bind(&attachment.id)
    .bind(round)
    .bind(task)
    .bind(&attachment.owner_id)
    .bind(&attachment.owner_kind)
    .bind(&attachment.import_id)
    .fetch_one(db)
    .await?;
    if !found {
        return Err(changed("attachment", &attachment.id));
    }
    Ok(())
}

async fn remove_attachment(
    db: &mut PgConnection,
    project: &str,
    attachment: &Attachment,
) -> Result<u64, Fault> {
    sqlx::query("DELETE FROM checklist.object_references WHERE project_id=$1 AND ref_kind='attachment' AND ref_id=$2")
        .bind(project).bind(&attachment.id).execute(&mut *db).await?;
    Ok(sqlx::query(
        "DELETE FROM checklist.attachments a WHERE project_id=$1 AND id=$2 AND task_id IS NULL
        AND sha256(convert_to(to_jsonb(a)::text,'UTF8'))=$3",
    )
    .bind(project)
    .bind(&attachment.id)
    .bind(&attachment.witness)
    .execute(db)
    .await?
    .rows_affected())
}

pub(crate) async fn apply_records(
    db: &mut PgConnection,
    project: &str,
    rows: &[Record],
) -> Result<(), Fault> {
    for row in rows {
        erase_capture_row(db, project, row).await?;
    }
    Ok(())
}

async fn erase_capture_row(
    db: &mut PgConnection,
    project: &str,
    row: &Record,
) -> Result<(), Fault> {
    match row.family {
        Family::Hold => {
            let result = sqlx::query(
                "DELETE FROM checklist.storage_holds h WHERE project_id=$1 AND id=$2
                AND kind='media_reference' AND sha256(convert_to(to_jsonb(h)::text,'UTF8'))=$3",
            )
            .bind(project)
            .bind(&row.id)
            .bind(&row.witness)
            .execute(&mut *db)
            .await?;
            if result.rows_affected() != 1 {
                return Err(changed(row.record_type(), &row.id));
            }
        }
        Family::Import if row.paired_attachment.is_some() => {
            let absent: bool = sqlx::query_scalar(
                "SELECT NOT EXISTS(SELECT FROM checklist.storage_jobs WHERE project_id=$1 AND id=$2)",
            )
            .bind(project)
            .bind(&row.id)
            .fetch_one(&mut *db)
            .await?;
            if !absent {
                return Err(changed(row.record_type(), &row.id));
            }
        }
        Family::Import => erase_job(db, project, &row.id, &row.witness, "attachment_import").await?,
        Family::Owner => {
            erase_job(db, project, &row.id, &row.witness, "media_attachment_owner").await?
        }
    }
    Ok(())
}

async fn erase_job(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    witness: &[u8],
    kind: &str,
) -> Result<(), Fault> {
    sqlx::query(
        "DELETE FROM checklist.object_references WHERE project_id=$1 AND ref_id=$2
        AND ref_kind IN ('attachment_import','storage_job')",
    )
    .bind(project)
    .bind(id)
    .execute(&mut *db)
    .await?;
    let changed_rows = sqlx::query(
        "DELETE FROM checklist.storage_jobs j WHERE project_id=$1 AND id=$2 AND kind=$3
        AND sha256(convert_to(to_jsonb(j)::text,'UTF8'))=$4",
    )
    .bind(project)
    .bind(id)
    .bind(kind)
    .bind(witness)
    .execute(db)
    .await?;
    if changed_rows.rows_affected() != 1 {
        return Err(changed("storage_job", id));
    }
    Ok(())
}

fn changed(family: &str, id: &str) -> Fault {
    Fault::Rule(
        "MEDIA_CONTEXT_CHANGED",
        json!({"check":"capture_record","record_type":family,"record_id":id}),
    )
}
