use super::super::head;
use super::{CommitOutcome, Pending};
use crate::versions::{Error, removing};
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) async fn verify_target(db: &mut PgConnection, row: &Pending) -> Result<(), Error> {
    let revision: Option<i64> = sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.tickets WHERE (project_id,id) =
           (SELECT project_id,ticket_id FROM checklist.objects WHERE id=$1)
         AND NOT purged AND NOT trashed",
    )
    .bind(row.object)
    .fetch_optional(&mut *db)
    .await?;
    if row.ticket_revision != revision || head(db, row.series).await? != row.previous {
        return Err(Error::Conflict);
    }
    if let Some(previous) = row.previous {
        sqlx::query_scalar::<_, i32>(
            "SELECT 1 FROM checklist.objects WHERE id=$1 AND state='available' FOR SHARE",
        )
        .bind(previous)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::Conflict)?;
        if removing(db, previous).await? {
            return Err(Error::Conflict);
        }
        if row.kind == "attachment" {
            sqlx::query_scalar::<_, i32>(
                "SELECT 1 FROM checklist.attachments a JOIN checklist.objects o ON o.project_id=a.project_id
                 WHERE o.id=$1 AND a.id=$2 AND a.task_id=o.ticket_id AND a.mode='managed' AND NOT a.unlinked
                 FOR UPDATE OF a",
            )
            .bind(row.object)
            .bind(row.series.to_string())
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::Conflict)?;
        }
    }
    Ok(())
}

pub(super) async fn replace_link(
    db: &mut PgConnection,
    project: &str,
    row: &Pending,
    kind: &str,
    representation: &str,
) -> Result<(), Error> {
    let series = row.series.to_string();
    if let Some(prior) = row.previous {
        sqlx::query(
            "UPDATE checklist.object_references SET active=false
             WHERE object_id=$1 AND project_id=$2 AND ref_kind=$3 AND ref_id=$4 AND representation=$5",
        ).bind(prior).bind(project).bind(kind).bind(&series).bind(representation)
        .execute(&mut *db).await?;
    }
    sqlx::query(
        "INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES($1,$2,$3,$4,$5,$6,true)",
    ).bind(row.object).bind(kind).bind(series).bind(representation).bind(project).bind(&row.ticket)
    .execute(db).await?;
    Ok(())
}

pub(super) async fn publish_attachment(
    db: &mut PgConnection,
    project: &str,
    row: &Pending,
    owner: bool,
) -> Result<(), Error> {
    let id = row.series.to_string();
    let measured = row.proof.bytes as i64;
    let hash = row.proof.sha256.as_slice();
    if row.previous.is_none() {
        let origin = if owner { "human_ui" } else { "worker" };
        let details = serde_json::json!({ "author": row.principal, "origin": origin });
        sqlx::query(
            "INSERT INTO checklist.attachments
             (project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,created_at,details)
             VALUES ($1,$2,1,$3,$2,$4,'managed','available',$5,$6,clock_timestamp(),$7)",
        ).bind(project).bind(&id).bind(&row.ticket).bind(&row.name).bind(hash).bind(measured).bind(details)
         .execute(&mut *db).await?;
    } else {
        let updated = sqlx::query(
            "UPDATE checklist.attachments SET revision=revision+1,name=$4,availability='available',sha256=$5,size=$6
             WHERE project_id=$1 AND id=$2 AND task_id=$3 AND mode='managed' AND NOT unlinked",
        ).bind(project).bind(&id).bind(&row.ticket).bind(&row.name).bind(hash).bind(measured)
         .execute(&mut *db).await?;
        if updated.rows_affected() != 1 {
            return Err(Error::Conflict);
        }
    }
    replace_link(db, project, row, "attachment", "original").await
}

pub(super) async fn publish(
    db: &mut PgConnection,
    project: &str,
    owner: bool,
    row: &Pending,
    upload: Uuid,
) -> Result<CommitOutcome, Error> {
    let moved = sqlx::query(
            "UPDATE checklist.objects o SET state='available',revision=revision+1,updated_at=clock_timestamp(),
                retain_until=(SELECT t.closed_at+make_interval(days=>p.closed_days)
                   FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
                   WHERE t.project_id=o.project_id AND t.id=o.ticket_id)
             WHERE id=$1 AND state='verifying'",
        ).bind(row.object).execute(&mut *db).await?;
    if moved.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    replace_link(db, project, row, "object_series", "current").await?;
    if row.kind == "attachment" {
        publish_attachment(db, project, row, owner).await?;
    }
    sqlx::query("UPDATE checklist.uploads SET state='published',revision=revision+1 WHERE id=$1")
        .bind(upload)
        .execute(db)
        .await?;
    let mut receipt = row.receipt(upload);
    receipt.state = "published".into();
    Ok(CommitOutcome::Published(receipt))
}
