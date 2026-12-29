use super::*;
pub(super) async fn phases(
    db: &mut PgConnection,
    prepared: &Prepared,
    remaining: &[&Value],
) -> Result<std::collections::BTreeMap<&'static str, Vec<Value>>> {
    let mut phases: std::collections::BTreeMap<&str, Vec<Value>> = Default::default();
    if remaining.is_empty() {
        return Ok(phases);
    }
    let mut tids = Vec::with_capacity(remaining.len());
    for o in remaining {
        tids.push(id(&o["task_id"])?);
    }
    let tasks = tickets::raw_many(db, &prepared.project, &tids).await?;
    let sql = "SELECT DISTINCT task_id::text FROM checklist.attempts WHERE project_id=$1 AND task_id=ANY($2::text[]) AND state='active'";
    let act: BTreeSet<String> = sqlx::query_scalar(sql)
        .bind(&prepared.project)
        .bind(&tids)
        .fetch_all(&mut *db)
        .await?
        .into_iter()
        .collect();
    for tid in tids {
        let task = tasks.get(tid).ok_or(Error::NotFound)?.clone();
        if act.contains(tid) {
            return Err(Fault::code("CLAIM_CONFLICT"));
        }
        let ph = if task["status_category"] == "review" && !task["current_manifest_id"].is_null() {
            "review"
        } else {
            "implementation"
        };
        phases.entry(ph).or_default().push(task);
    }
    Ok(phases)
}
pub(super) async fn create_group(
    db: &mut PgConnection,
    w: &mut checklist_store_triage::TriageWrite<'_>,
    batch: &Value,
    args: &Value,
    phase: &str,
    tasks: &[Value],
) -> Result<(String, Value)> {
    let label = if phase == "review" {
        "Review"
    } else {
        "Implementation"
    };
    let name = match args.get("name") {
        Some(n) => string(n, 200, false)?.to_owned(),
        None => format!(
            "{label}: {} · remaining",
            batch["triage_name"].as_str().unwrap_or("Batch")
        ),
    };
    let purpose = match args.get("purpose") {
        Some(p) => string(p, 16000, false)?,
        None => "Continue only failed or remaining tickets from the fixed batch.",
    };
    let triage = w.create(db, &name, json!({"purpose":purpose})).await?;
    let mut rev = 1;
    for t in tasks {
        let body = json!({"group_id":triage,"expected_revision":rev,"task_id":t["id"],"expected_task_revision":t["revision"],"action":"add"});
        w.membership(db, &body).await?;
        let sql = "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2";
        rev = sqlx::query_scalar::<_, i64>(sql)
            .bind(w.project)
            .bind(&triage)
            .fetch_one(&mut *db)
            .await?;
    }
    let proj = checklist_store_triage::projection::project_view(db, w.project, &triage).await?;
    Ok((triage, proj))
}
