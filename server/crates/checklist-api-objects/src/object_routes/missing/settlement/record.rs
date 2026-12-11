use super::{
    Error, Family, PgConnection, Requirement, Value, checked_now, json, original_loss_valid,
};
pub(super) async fn record(
    db: &mut PgConnection,
    project: &str,
    target: &Requirement,
    principal: &str,
) -> Result<(Value, bool), Error> {
    if let Some(loss) = target.settled_loss.clone() {
        return Ok((loss, false));
    }
    let prior = target
        .original_loss
        .as_ref()
        .filter(|loss| original_loss_valid(loss, target));
    let original = prior.cloned().unwrap_or_else(|| json!({
        "found_at":checked_now(),"last_known_sha256":target.sha256,"last_known_size":target.size,
    }));
    let loss = storage_loss(project, target, &original);
    if target.family == Family::AttachmentOriginal && prior.is_none() {
        record_original(db, project, target, &original).await?;
    } else if target.family == Family::SourceCapture && target.authority_record_id.is_none() {
        mark_capture_incomplete(db, project, target).await?;
    }
    sqlx::query("UPDATE checklist.objects SET state='missing',revision=revision+1,updated_at=clock_timestamp()
        WHERE id=$1 AND state='available'")
        .bind(target.object_id).execute(&mut *db).await?;
    save_loss(db, project, target, principal, &loss).await?;
    Ok((loss, prior.is_none()))
}

fn storage_loss(project: &str, target: &Requirement, original: &Value) -> Value {
    let mut loss = target.view(project, "settled");
    let fields = loss.as_object_mut().expect("managed loss object");
    fields.remove("revision");
    fields.extend(json!({
        "kind":"file","format":1,"found_at":original["found_at"],
        "last_known_sha256":original["last_known_sha256"],"last_known_size":original["last_known_size"],
    }).as_object_mut().expect("managed loss metadata").clone());
    if target.family == Family::SourceCapture {
        loss["capture_state"] = json!("incomplete");
    }
    loss
}

pub(super) fn result(
    project: &str,
    target: &Requirement,
    original_only: bool,
    loss: Value,
    changed: bool,
) -> Value {
    if original_only {
        return json!({"project_id":project,"attachment_id":target.record_id,"task_id":target.task_id,
            "revision":target.revision + i64::from(changed),"availability":"original_missing",
            "original_loss":{
                "found_at":loss["found_at"],"last_known_sha256":loss["last_known_sha256"],
                "last_known_size":loss["last_known_size"]},
        });
    }
    let mut view = target.view(project, "settled");
    if changed
        && (target.family == Family::AttachmentOriginal
            || target.family == Family::SourceCapture && target.authority_record_id.is_none())
    {
        view["revision"] = json!(target.revision + 1);
    }
    if target.family == Family::SourceCapture {
        view["capture_state"] = json!("incomplete");
    }
    view["loss"] = loss;
    view
}

async fn record_original(
    db: &mut PgConnection,
    project: &str,
    target: &Requirement,
    loss: &Value,
) -> Result<(), Error> {
    let changed = sqlx::query(include_str!("../record_original_loss.sql"))
        .bind(project)
        .bind(&target.record_id)
        .bind(target.revision)
        .bind(loss)
        .execute(db)
        .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

async fn mark_capture_incomplete(
    db: &mut PgConnection,
    project: &str,
    target: &Requirement,
) -> Result<(), Error> {
    let changed = sqlx::query(include_str!("../record_capture_loss.sql"))
        .bind(project)
        .bind(&target.record_id)
        .bind(target.revision)
        .execute(db)
        .await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

async fn save_loss(
    db: &mut PgConnection,
    project: &str,
    target: &Requirement,
    principal: &str,
    loss: &Value,
) -> Result<(), Error> {
    sqlx::query(
        include_str!("../save_project_loss.sql"),
    ).bind(target.loss_id(project)).bind(project).bind(&target.record_id).bind(json!({
        "object_id":target.object_id,"family":target.family,"authority_record_id":target.authority_record_id,
        "actor":principal,"loss":loss,
    })).execute(db).await?;
    Ok(())
}
