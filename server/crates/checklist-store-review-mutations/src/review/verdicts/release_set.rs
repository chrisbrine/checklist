use super::*;
use serde_json::Map;

pub(in crate::review) struct CompletionContext<'a> {
    pub subject: &'a Subject<'a>,
    pub store: Option<&'a crate::review::DirectionProof<'a>>,
    pub archives: &'a crate::review::Archives,
}

pub(in crate::review) async fn complete_release_set(
    db: &mut PgConnection,
    project: &str,
    tasks: &[String],
    args: &Value,
    context: CompletionContext<'_>,
) -> Result<TransactionWork<Value>> {
    super::super::authorize(db, project, context.subject).await?;
    let revisions = member_revisions(args, tasks)?;
    let cursors = optional_map(args, "direction_cursors")?;
    let mut not_ready = Vec::new();
    let mut verified = Vec::new();
    for task in tasks {
        super::super::lock_ticket(db, project, task).await?;
        let mut work = Review::load(db, project, task, actor(context.subject)).await?;
        work.store = context.store.copied();
        work.archives = context.archives.clone();
        work.write = true;
        if revisions.is_some_and(|map| map[task] != work.ticket["revision"]) {
            return Err(Fault::Rule("REVISION_CONFLICT", json!({"task_id":task})));
        }
        let cursor = cursors.and_then(|map| map.get(task));
        match verify_member(db, &work, cursor).await {
            Ok(manifest) => verified.push((work, manifest)),
            Err(Fault::Rule(code, details)) => not_ready.push(json!({
                "task_id":task,"task_key":work.ticket["key"],"code":code,"details":details
            })),
            Err(error) => return Err(error),
        }
    }
    finish_members(db, tasks, &args["release_set"], verified, not_ready).await
}

async fn finish_members(
    db: &mut PgConnection,
    tasks: &[String],
    release_set: &Value,
    verified: Vec<(Review<'_>, targets::Manifest)>,
    not_ready: Vec<Value>,
) -> Result<TransactionWork<Value>> {
    if !not_ready.is_empty() {
        return Err(Fault::Rule(
            "RELEASE_SET_NOT_READY",
            json!({
                "release_set":release_set,"not_ready":not_ready,
            }),
        ));
    }

    let mut result = TransactionWork::new(json!({
        "release_set":release_set,"completed_task_ids":tasks
    }));
    for (mut work, manifest) in verified {
        completion::finish_ticket(db, &mut work, &manifest, &Value::Null, None).await?;
        result.events.extend(work.events);
    }
    Ok(result)
}

async fn verify_member(
    db: &mut PgConnection,
    work: &Review<'_>,
    cursor: Option<&Value>,
) -> Result<targets::Manifest> {
    let input = cursor.map_or_else(|| json!({}), |value| json!({"direction_cursor":value}));
    directions::validate(db, work, &input).await?;
    let target = id(&work.ticket["release_hold"]["manifest_id"])?;
    let manifest = targets::load_manifest(db, work, target).await?;
    if let Some(code) = completion_blocker(db, work, &manifest, false, None, true).await? {
        return Err(Fault::code(code));
    }
    Ok(manifest)
}

fn member_revisions<'a>(
    args: &'a Value,
    tasks: &[String],
) -> Result<Option<&'a Map<String, Value>>> {
    if tasks.is_empty() {
        return Err(Fault::code("NOT_FOUND"));
    }
    let revisions = optional_map(args, "expected_task_revisions")?;
    if revisions.is_some_and(|map| {
        map.len() != tasks.len() || tasks.iter().any(|task| !map.contains_key(task))
    }) {
        return Err(Fault::code("REVISION_CONFLICT"));
    }

    Ok(revisions)
}

fn optional_map<'a>(args: &'a Value, field: &str) -> Result<Option<&'a Map<String, Value>>> {
    args.get(field)
        .map(|value| {
            value.as_object().ok_or_else(|| {
                Fault::Rule(
                    "INVALID_INPUT",
                    json!({"field":field,"expected":"object keyed by task ID"}),
                )
            })
        })
        .transpose()
}
