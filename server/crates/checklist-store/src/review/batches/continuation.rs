use super::*;

async fn active_tasks(db: &mut PgConnection, batch: &Value) -> Result<BTreeSet<String>> {
    Ok(sqlx::query_scalar(
        "SELECT task_id::text FROM checklist.attempts WHERE project_id=$1
         AND details->>'batch_id'=$2 AND details->>'batch_digest'=$3 AND phase=$4 AND state='active'",
    ).bind(id(&batch["project_id"])?).bind(id(&batch["id"])?)
     .bind(string(&batch["digest"],64,false)?).bind(string(&batch["phase"],20,false)?)
     .fetch_all(db).await?.into_iter().collect())
}

pub(super) async fn work(
    db: &mut PgConnection,
    prepared: &Prepared,
    batch: &Value,
    method: &str,
    args: &Value,
    subject: &Subject<'_>,
    store: Option<&crate::Store>,
) -> Result<TransactionWork<Value>> {
    let selected = members(&args["members"])?;
    let release = method == "batch_release";
    let phase = if method == "batch_submit" {
        "implementation"
    } else if release {
        string(&batch["phase"], 20, false)?
    } else {
        "review"
    };
    if batch["phase"] != phase {
        return Err(Fault::code("INVALID_TRANSITION"));
    }
    let mut tasks = BTreeSet::new();
    let mut attempts = BTreeSet::new();
    let mut inputs = Vec::with_capacity(selected.len());
    for member in selected {
        let attempt_id = id(&member["attempt_id"])?;
        let attempt: Value = sqlx::query_scalar(
            "SELECT details || jsonb_build_object('task_id',task_id,'phase',phase,'state',state)
             FROM checklist.attempts WHERE project_id=$1 AND id=$2",
        )
        .bind(&prepared.project)
        .bind(attempt_id)
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(|| Fault::code("STALE_CLAIM"))?;
        if attempt["batch_id"] != batch["id"]
            || attempt["batch_digest"] != batch["digest"]
            || attempt["phase"] != phase
            || attempt["state"] != "active"
        {
            return Err(Fault::code("STALE_CLAIM"));
        }
        let task = id(&attempt["task_id"])?;
        if member
            .get("task_id")
            .is_some_and(|supplied| supplied != task)
        {
            return Err(Fault::code("STALE_CLAIM"));
        }
        if !tasks.insert(task.to_owned()) || !attempts.insert(attempt_id.to_owned()) {
            return Err(Fault::code(if release {
                "INVALID_INPUT"
            } else {
                "REVISION_CONFLICT"
            }));
        }
        if !prepared.tasks.iter().any(|prepared| prepared == task) {
            return Err(Fault::code("REVISION_CONFLICT"));
        }
        let mut input = member.clone();
        input
            .as_object_mut()
            .ok_or_else(|| Fault::code("INVALID_INPUT"))?;
        input["task_id"] = json!(task);
        if release {
            input["reason"] = json!(string(&args["reason"], 16000, false)?.trim());
            if let Some(report) = args.get("final_report") {
                input["final_report"] = report.clone();
            }
        }
        inputs.push(input);
    }
    if !release && tasks != active_tasks(db, batch).await? {
        return Err(Fault::code("REVISION_CONFLICT"));
    }
    let action = if release {
        "work_release"
    } else if method == "batch_submit" {
        "work_submit"
    } else {
        "review_record"
    };
    let mut work = TransactionWork::new(context(batch));
    let mut results = Vec::with_capacity(inputs.len());
    for input in &inputs {
        let result = if release {
            let index = prepared
                .tasks
                .iter()
                .position(|task| Some(task.as_str()) == input["task_id"].as_str())
                .ok_or(Error::Conflict)?;
            authority::apply(
                db,
                &prepared.authority[index],
                action,
                input,
                borrowed(subject),
                None,
            )
            .await
            .map_err(fault)?
        } else {
            super::super::apply_member_with_store(
                db,
                &prepared.project,
                action,
                input,
                subject,
                store,
                &prepared.archives,
            )
            .await?
        };
        let mut result = merge(&mut work, result);
        let task = tickets::raw(db, &prepared.project, id(&input["task_id"])?).await?;
        result["task_id"] = task["id"].clone();
        result["key"] = task["key"].clone();
        result["title"] = task["title"].clone();
        results.push(result);
    }
    work.outcome["results"] = json!(results);
    if release {
        work.outcome["released_task_ids"] = json!(tasks);
    } else {
        work.outcome["phase_completed"] = json!(phase);
    }
    event(
        &mut work,
        batch,
        subject,
        if release {
            "batch_released"
        } else if method == "batch_submit" {
            "batch_submitted"
        } else {
            "batch_reviewed"
        },
        json!({"batch_id":batch["id"],"task_ids":tasks,"phase_completed":phase,
        "reason":args.get("reason")}),
    )?;
    Ok(work)
}

pub(super) async fn complete(
    db: &mut PgConnection,
    prepared: &Prepared,
    batch: &Value,
    args: &Value,
    subject: &Subject<'_>,
    store: Option<&crate::Store>,
) -> Result<TransactionWork<Value>> {
    not_discarded(db, batch).await?;
    let outcomes = projection::outcomes(db, batch).await?;
    let policy = completion_policy(batch);
    let mut work = TransactionWork::new(context(batch));
    work.outcome["policy"] = json!(policy);
    if holds_passing(batch, &outcomes) {
        work.outcome["completed_task_ids"] = json!([]);
        work.outcome["held_task_ids"] = json!(
            outcomes
                .iter()
                .filter(|outcome| outcome["accepted"] == true)
                .map(|outcome| outcome["task_id"].clone())
                .collect::<Vec<_>>()
        );
        work.outcome["reason"] = json!("project_override_holds_passing");
        return Ok(work);
    }
    let candidates: Vec<_> = completion_candidates(&outcomes).collect();
    let empty_cursors = json!({});
    let cursors = args
        .get("expected_direction_cursors")
        .unwrap_or(&empty_cursors)
        .as_object()
        .ok_or_else(|| Fault::code("DIRECTION_CURSOR_REQUIRED"))?;
    let expected: BTreeSet<_> = candidates
        .iter()
        .map(|outcome| id(&outcome["task_id"]))
        .collect::<Result<_>>()?;
    if cursors.keys().map(String::as_str).collect::<BTreeSet<_>>() != expected
        || cursors
            .values()
            .any(|cursor| cursor.as_str().is_none_or(|cursor| cursor.is_empty()))
    {
        return Err(Fault::code("DIRECTION_CURSOR_REQUIRED"));
    }
    let mut completed = Vec::new();
    let mut blockers = Vec::new();
    for outcome in candidates {
        let task = id(&outcome["task_id"])?;
        let input = json!({"task_id":task,"expected_revision":outcome["task_revision"],
            "current_manifest_id":outcome["target_manifest_id"],"direction_cursor":cursors[task],
            "accepted_verdict_ids":outcome["accepted_verdict_ids"]});
        let mut member = db.begin().await?;
        match super::super::complete_member_with_store(
            &mut member,
            &prepared.project,
            &input,
            subject,
            store,
            &prepared.archives,
        )
        .await
        {
            Ok(result) => {
                member.commit().await?;
                merge(&mut work, result);
                completed.push(task.to_owned());
            }
            Err(Fault::Rule(code, details)) => {
                member.rollback().await?;
                blockers.push(json!({"task_id":task,"key":outcome["key"],"title":outcome["title"],"code":code,"details":details}));
            }
            Err(error) => {
                member.rollback().await?;
                return Err(error);
            }
        }
    }
    work.outcome["completed_task_ids"] = json!(completed);
    work.outcome["blockers"] = json!(blockers);
    work.outcome["batch"] = projection::project(db, batch).await?;
    event(
        &mut work,
        batch,
        subject,
        "batch_passing_completed",
        json!({"batch_id":batch["id"],
        "completed_task_ids":completed,"blockers":blockers}),
    )?;
    Ok(work)
}

fn completion_policy(batch: &Value) -> &str {
    batch["policy_snapshot"]["review_batch_policy"]
        .as_str()
        .unwrap_or("complete_passing_independently")
}

pub(super) fn holds_passing(batch: &Value, outcomes: &[Value]) -> bool {
    completion_policy(batch) == "hold_passing_for_batch"
        && outcomes
            .iter()
            .any(|outcome| outcome["accepted"] != true && outcome["completed"] != true)
}

pub(super) fn completion_candidates(outcomes: &[Value]) -> impl Iterator<Item = &Value> {
    outcomes
        .iter()
        .filter(|outcome| outcome["accepted"] == true && outcome["completed"] != true)
}

pub(super) async fn retriage(
    db: &mut PgConnection,
    prepared: &Prepared,
    batch: &Value,
    args: &Value,
    subject: &Subject<'_>,
) -> Result<TransactionWork<Value>> {
    not_discarded(db, batch).await?;
    let outcomes = projection::outcomes(db, batch).await?;
    let remaining: Vec<_> = outcomes
        .iter()
        .filter(|outcome| outcome["accepted"] != true && outcome["completed"] != true)
        .collect();
    let mut phases: std::collections::BTreeMap<&str, Vec<Value>> =
        std::collections::BTreeMap::new();
    for outcome in &remaining {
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
    let mut work = TransactionWork::new(context(batch));
    if remaining.is_empty() {
        work.outcome["triage"] = Value::Null;
        work.outcome["task_ids"] = json!([]);
        work.outcome["reason"] = json!("no_remaining_tasks");
        return Ok(work);
    }
    let author = actor(subject);
    let mut writer = crate::triages::TriageWrite {
        project: &prepared.project,
        actor: &author,
        events: Vec::new(),
    };
    let mut groups = Vec::new();
    for (phase, tasks) in phases {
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
        for task in &tasks {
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
            .bind(&prepared.project)
            .bind(&triage)
            .fetch_one(&mut *db)
            .await?;
        }
        groups.push(crate::triages::project_view(db, &prepared.project, &triage).await?);
        event(
            &mut work,
            batch,
            subject,
            "batch_remaining_retriaged",
            json!({"batch_id":batch["id"],
            "triage_id":triage,"phase":phase,"task_ids":tasks.iter().map(|task| task["id"].clone()).collect::<Vec<_>>()}),
        )?;
    }
    work.events.extend(writer.events);
    work.outcome["task_ids"] = json!(
        remaining
            .iter()
            .map(|outcome| outcome["task_id"].clone())
            .collect::<Vec<_>>()
    );
    work.outcome["triage"] = if groups.len() == 1 {
        groups[0].clone()
    } else {
        Value::Null
    };
    work.outcome["triages"] = json!(groups);
    Ok(work)
}
