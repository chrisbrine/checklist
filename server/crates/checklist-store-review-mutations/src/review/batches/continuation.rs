mod finishing;
mod selection;
#[derive(Clone, Copy)]
pub(super) struct WorkContext<'a> {
    pub subject: &'a Subject<'a>,
    pub store: Option<&'a crate::review::DirectionProof<'a>>,
}
mod remaining;
use super::*;

async fn active_tasks(db: &mut PgConnection, batch: &Value) -> Result<BTreeSet<String>> {
    Ok(sqlx::query_scalar(
        "SELECT task_id::text FROM checklist.attempts WHERE project_id=$1
         AND details->>'batch_id'=$2 AND details->>'batch_digest'=$3 AND phase=$4 AND state='active'",
    ).bind(id(&batch["project_id"])?).bind(id(&batch["id"])?)
     .bind(string(&batch["digest"],64,false)?).bind(string(&batch["phase"],20,false)?)
     .fetch_all(db).await?.into_iter().collect())
}

fn batch_action(method: &str, release: bool) -> (&'static str, &'static str) {
    if release {
        ("work_release", "batch_released")
    } else if method == "batch_submit" {
        ("work_submit", "batch_submitted")
    } else {
        ("review_record", "batch_reviewed")
    }
}

async fn attach_task_headers(
    db: &mut PgConnection,
    project: &str,
    results: &mut [Value],
    task_ids: &[&str],
) -> Result<()> {
    let loaded = tickets::raw_many(db, project, task_ids).await?;
    for (result, tid) in results.iter_mut().zip(task_ids) {
        let task = loaded.get(*tid).ok_or(Error::NotFound)?;
        (result["task_id"], result["key"], result["title"]) = (
            task["id"].clone(),
            task["key"].clone(),
            task["title"].clone(),
        );
    }
    Ok(())
}

pub(super) async fn work(
    db: &mut PgConnection,
    prepared: &Prepared,
    batch: &Value,
    method: &str,
    args: &Value,
    context: WorkContext<'_>,
) -> Result<TransactionWork<Value>> {
    let selected = members(&args["members"])?;
    let (release, phase) = work_phase(batch, method)?;
    let sel = selection::Selection {
        prepared,
        batch,
        args,
        phase,
        release,
    };
    let (tasks, inputs) = sel.inputs(db, selected).await?;
    let (action, ev_kind) = batch_action(method, release);
    let mut work = TransactionWork::new(super::context(batch));
    let (mut results, mut task_ids) = (
        Vec::with_capacity(inputs.len()),
        Vec::with_capacity(inputs.len()),
    );
    for input in &inputs {
        let result = selection::apply_member(db, prepared, action, input, context, release).await?;
        results.push(merge(&mut work, result));
        task_ids.push(id(&input["task_id"])?);
    }
    attach_task_headers(db, &prepared.project, &mut results, &task_ids).await?;
    work.outcome["results"] = json!(results);
    if release {
        work.outcome["released_task_ids"] = json!(tasks);
    } else {
        work.outcome["phase_completed"] = json!(phase);
    }
    let pl = json!({"batch_id":batch["id"],"task_ids":tasks,"phase_completed":phase,"reason":args.get("reason")});
    event(&mut work, batch, context.subject, ev_kind, pl)?;
    Ok(work)
}

pub(super) async fn complete(
    db: &mut PgConnection,
    prepared: &Prepared,
    batch: &Value,
    args: &Value,
    subject: &Subject<'_>,
    store: Option<&crate::review::DirectionProof<'_>>,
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
    let cursors = finishing::cursors(
        args.get("expected_direction_cursors")
            .unwrap_or(&empty_cursors),
        &candidates,
    )?;
    let mut completed = Vec::new();
    let mut blockers = Vec::new();
    for outcome in candidates {
        let task = id(&outcome["task_id"])?;
        match finishing::member(
            db,
            prepared,
            outcome,
            task,
            &cursors[task],
            WorkContext { subject, store },
        )
        .await?
        {
            finishing::Completed::Pass(result) => {
                merge(&mut work, result);
                completed.push(task.to_owned());
            }
            finishing::Completed::Blocked(value) => blockers.push(value),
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
    let phases = remaining::phases(db, prepared, &remaining).await?;
    let mut work = TransactionWork::new(context(batch));
    if remaining.is_empty() {
        work.outcome["triage"] = Value::Null;
        work.outcome["task_ids"] = json!([]);
        work.outcome["reason"] = json!("no_remaining_tasks");
        return Ok(work);
    }
    let author = actor(subject);
    let mut writer = checklist_store_triage::TriageWrite {
        project: &prepared.project,
        actor: &author,
        events: Vec::new(),
    };
    let mut groups = Vec::new();
    for (phase, tasks) in phases {
        let (triage, group) =
            remaining::create_group(db, &mut writer, batch, args, phase, &tasks).await?;
        groups.push(group);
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

fn work_phase<'a>(batch: &'a Value, method: &str) -> Result<(bool, &'a str)> {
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

    Ok((release, phase))
}
