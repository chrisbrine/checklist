use super::*;

pub(in crate::review) async fn command_tasks(
    db: &mut PgConnection,
    p: &str,
    method: &str,
    args: &Value,
) -> Result<Vec<String>> {
    let rows = match method {
        "work_submit" | "review_record" | "review_draft_save" | "review_evidence_add" => {
            vec![attempts::load(db, p, id(&args["attempt_id"])?).await?.task]
        }
        "review_draft_submit" => {
            let attempt = args
                .get("attempt_id")
                .or_else(|| args.get("review_attempt_id"));
            vec![
                attempts::load(db, p, id(attempt.unwrap_or(&Value::Null))?)
                    .await?
                    .task,
            ]
        }
        "finding_waive" | "finding_severity_set" => {
            vec![findings::load(db, p, id(&args["finding_id"])?).await?.task]
        }
        "release_set_complete" => {
            sqlx::query_scalar(
                "SELECT id::text FROM checklist.tickets WHERE project_id=$1
                  AND details->'release_hold'->>'release_set'=$2 ORDER BY id",
            )
            .bind(p)
            .bind(text(args, "release_set", 200)?)
            .fetch_all(db)
            .await?
        }
        "review_request" | "task_complete" => vec![id(&args["task_id"])?.to_owned()],
        _ => return Err(Fault::code("UNSUPPORTED_METHOD")),
    };
    Ok(rows)
}

async fn namespaces(
    db: &mut PgConnection,
    project: &str,
    tasks: &[String],
) -> Result<BTreeSet<String>> {
    Ok(sqlx::query_scalar(
        "SELECT DISTINCT r.storage_id::text FROM checklist.attempts a
         JOIN checklist.reservations r ON r.project_id=a.project_id AND r.attempt_id=a.id
         WHERE a.project_id=$1 AND a.task_id=ANY($2::text[]) AND r.storage_id IS NOT NULL
           AND ((a.state='active' AND r.released_at IS NULL) OR
                (a.state='submitted' AND r.released_at=a.ended_at AND EXISTS (
                 SELECT 1 FROM checklist.tickets t JOIN checklist.manifests m
                  ON m.project_id=t.project_id AND m.task_id=t.id AND m.id=t.current_manifest_id
                 WHERE t.project_id=a.project_id AND t.id=a.task_id AND m.attempt_id=a.id)))",
    )
    .bind(project)
    .bind(tasks)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect())
}

pub(in crate::review) fn method_touches_reservations(method: &str) -> bool {
    matches!(
        method,
        "work_submit" | "review_record" | "review_draft_save" | "review_draft_submit"
    )
}

async fn lock_storage_ids(db: &mut PgConnection, storage: &BTreeSet<String>) -> Result<()> {
    if storage.is_empty() {
        return Ok(());
    }
    let ids: Vec<&str> = storage.iter().map(String::as_str).collect();
    sqlx::query(
        "SELECT id FROM checklist.reservation_storage
         WHERE id = ANY($1::text[])
         ORDER BY id FOR UPDATE",
    )
    .bind(&ids)
    .execute(&mut *db)
    .await?;
    Ok(())
}

pub(in crate::review) async fn lock_tasks(
    db: &mut PgConnection,
    project: &str,
    tasks: &[String],
    lock_reservations: bool,
) -> Result<()> {
    let storage = if lock_reservations {
        let storage = namespaces(db, project, tasks).await?;
        lock_storage_ids(db, &storage).await?;
        storage
    } else {
        BTreeSet::new()
    };
    sqlx::query("SELECT index_ready FROM checklist.epic_reference_fence FOR SHARE")
        .execute(&mut *db)
        .await?;
    checklist_store_core::lock_project_work(db, project).await?;
    if lock_reservations && !namespaces(db, project, tasks).await?.is_subset(&storage) {
        sqlx::query(
            "DO $$ BEGIN RAISE EXCEPTION USING ERRCODE='40001',
          MESSAGE='Review reservation lock set changed'; END $$",
        )
        .execute(db)
        .await?;
        return Err(Error::Conflict.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::method_touches_reservations;

    #[test]
    fn skips_reservation_locks_for_non_reservation_review_methods() {
        for method in [
            "work_submit",
            "review_record",
            "review_draft_save",
            "review_draft_submit",
        ] {
            assert!(method_touches_reservations(method), "{method}");
        }
        for method in [
            "review_evidence_add",
            "finding_waive",
            "finding_severity_set",
            "review_request",
            "task_complete",
            "release_set_complete",
        ] {
            assert!(!method_touches_reservations(method), "{method}");
        }
    }
}
