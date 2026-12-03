use super::*;
pub(super) async fn phases(
    db: &mut PgConnection,
    prepared: &Prepared,
    remaining: &[&Value],
) -> Result<std::collections::BTreeMap<&'static str, Vec<Value>>> {
    let mut phases: std::collections::BTreeMap<&str, Vec<Value>> =
        std::collections::BTreeMap::new();
    for outcome in remaining {
        let task = tickets::raw(db, &prepared.project, id(&outcome["task_id"])?).await?;
        let active: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM checklist.attempts WHERE project_id=$1 AND task_id=$2 AND state='active')",
        ).bind(&prepared.project).bind(id(&task["id"])?).fetch_one(&mut *db).await?;
        if active {
            return Err(Fault::code("CLAIM_CONFLICT"));
        }
        let phase = if task["status_category"] == "review" && !task["current_manifest_id"].is_null()
        {
            "review"
        } else {
            "implementation"
        };
        phases.entry(phase).or_default().push(task);
    }

    Ok(phases)
}
pub(super) async fn create_group(
    db: &mut PgConnection,
    writer: &mut checklist_store_triage::TriageWrite<'_>,
    batch: &Value,
    args: &Value,
    phase: &str,
    tasks: &[Value],
) -> Result<(String, Value)> {
    let name = match args.get("name") {
        Some(name) => string(name, 200, false)?.to_owned(),
        None => format!(
            "{}: {} · remaining",
            if phase == "review" {
                "Review"
            } else {
                "Implementation"
            },
            batch["triage_name"].as_str().unwrap_or("Batch")
        ),
    };
    let purpose = match args.get("purpose") {
        Some(purpose) => string(purpose, 16000, false)?,
        None => "Continue only failed or remaining tickets from the fixed batch.",
    };
    let triage = writer.create(db, &name, json!({"purpose":purpose})).await?;
    let mut revision = 1;
    for task in tasks {
        writer
            .membership(
                db,
                &json!({"group_id":triage,"expected_revision":revision,
                "task_id":task["id"],"expected_task_revision":task["revision"],"action":"add"}),
            )
            .await?;
        revision = sqlx::query_scalar::<_, i64>(
            "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2",
        )
        .bind(writer.project)
        .bind(&triage)
        .fetch_one(&mut *db)
        .await?;
    }
    let projection =
        checklist_store_triage::projection::project_view(db, writer.project, &triage).await?;

    Ok((triage, projection))
}
