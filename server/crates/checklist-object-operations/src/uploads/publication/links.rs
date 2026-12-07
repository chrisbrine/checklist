use super::super::head;
use super::{CommitOutcome, Pending};
use crate::versions::{Error, removing};
use sqlx::PgConnection;
use uuid::Uuid;

pub(super) async fn verify_target(db: &mut PgConnection, row: &Pending) -> Result<(), Error> {
    let revision: Option<i64> = sqlx::query_scalar(include_str!("ticket_revision.sql"))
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
            sqlx::query_scalar::<_, i32>(include_str!("managed_attachment_lock.sql"))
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
        sqlx::query(include_str!("retire_attachment_link.sql"))
            .bind(prior)
            .bind(project)
            .bind(kind)
            .bind(&series)
            .bind(representation)
            .execute(&mut *db)
            .await?;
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
    let moved = sqlx::query(include_str!("available_object.sql"))
        .bind(row.object)
        .execute(&mut *db)
        .await?;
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
