use super::*;
use checklist_store_review::evidence_target::acceptance_revision_changed;
use checklist_store_review_mutations::review::Manifest;
use std::collections::HashMap;

#[derive(sqlx::FromRow)]
struct ManifestRow {
    task_id: String,
    #[sqlx(flatten)]
    manifest: Manifest,
}

pub(super) async fn collect(
    db: &mut PgConnection,
    project: &str,
    members: &[String],
    subject: &Subject<'_>,
    archives: &review::Archives,
) -> Result<(Vec<Value>, Vec<Value>)> {
    if members.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let refs: Vec<&str> = members.iter().map(String::as_str).collect();
    let tasks_by_id = tickets::raw_many(db, project, &refs).await?;
    let reqs_by_task = requests_many(db, project, &refs).await?;
    let items = classify(members, &tasks_by_id, &reqs_by_task)?;
    let ctx = if items.iter().any(|(_, _, open)| open.is_ok()) {
        Some(load_context(db, project, &tasks_by_id).await?)
    } else {
        None
    };
    let (mut tasks, mut not_ready) = (Vec::new(), Vec::new());
    for (member, task, open) in items {
        let Ok(open) = open else {
            let reason = open.unwrap_err();
            not_ready.push(unavailable(member, task, reason.into()));
            continue;
        };
        let (cfg, manifests) = ctx.as_ref().ok_or(Error::Conflict)?;
        let (ready, skipped) = select(
            db,
            (project, member, task),
            (cfg, manifests, &open),
            (subject, archives),
        )
        .await?;
        tasks.extend(ready);
        not_ready.extend(skipped);
    }
    attach_contributors(db, project, &mut tasks).await?;
    Ok((tasks, not_ready))
}

type Item<'a> = (
    &'a str,
    &'a Value,
    std::result::Result<Vec<&'a Value>, &'static str>,
);

fn classify<'a>(
    members: &'a [String],
    tasks: &'a HashMap<String, Value>,
    reqs: &'a HashMap<String, Value>,
) -> Result<Vec<Item<'a>>> {
    members
        .iter()
        .map(|member| {
            let task = tasks.get(member).ok_or(Error::NotFound)?;
            let list = reqs
                .get(member)
                .and_then(Value::as_array)
                .map_or(&[][..], Vec::as_slice);
            Ok((member.as_str(), task, open_requests(task, list)))
        })
        .collect()
}

fn unavailable(member: &str, task: &Value, reason: String) -> Value {
    json!({"task_id":member,"key":task["key"],"reason":reason})
}

fn open_requests<'a>(
    task: &Value,
    reqs: &'a [Value],
) -> std::result::Result<Vec<&'a Value>, &'static str> {
    let claimed = !task["active_attempt_id"].is_null()
        || !task["active_verification_request_id"].is_null()
        || reqs
            .iter()
            .any(|r| matches!(r["state"].as_str(), Some("active" | "human_pending")));
    if claimed {
        return Err("review already claimed");
    }
    let open: Vec<_> = reqs.iter().filter(|r| r["state"] == "queued").collect();
    if open.is_empty() {
        return Err("no open review request");
    }
    Ok(open)
}

async fn load_context(
    db: &mut PgConnection,
    project: &str,
    tasks: &HashMap<String, Value>,
) -> Result<(Value, HashMap<(String, String), Manifest>)> {
    let settings = checklist_store_projects::project(db, project).await?;
    let mids: Vec<&str> = tasks
        .values()
        .filter_map(|t| t["current_manifest_id"].as_str())
        .collect();
    if mids.is_empty() {
        return Ok((settings, HashMap::new()));
    }
    let rows: Vec<ManifestRow> = sqlx::query_as(
        "SELECT task_id::text,id::text,attempt_id::text AS attempt,digest::bytea,acceptance_revision::bigint,details FROM checklist.manifests WHERE project_id=$1 AND id=ANY($2::text[])",
    )
    .bind(project)
    .bind(&mids)
    .fetch_all(&mut *db)
    .await?;
    Ok((
        settings,
        rows.into_iter()
            .map(|r| ((r.task_id, r.manifest.id.clone()), r.manifest))
            .collect(),
    ))
}

async fn select(
    db: &mut PgConnection,
    (project, member, task): (&str, &str, &Value),
    (cfg, manifests, open): (&Value, &HashMap<(String, String), Manifest>, &[&Value]),
    (subject, archives): (&Subject<'_>, &review::Archives),
) -> Result<(Vec<Value>, Vec<Value>)> {
    if task["purged"] == true || cfg["archived"] == true {
        return Err(Fault::code("NOT_FOUND"));
    }
    let (mut tasks, mut not_ready, mut selected) = (Vec::new(), Vec::new(), None::<String>);
    for request in open {
        if let Some(chosen) = &selected {
            let msg = format!(
                "batch_prepare accepts one request per task; chose oldest ready request {chosen}, omitted {}",
                id(&request["id"])?
            );
            not_ready.push(unavailable(member, task, msg));
            continue;
        }
        if request["gate"] == "human_approval" {
            let msg = "human approval requires the owner channel".into();
            not_ready.push(unavailable(member, task, msg));
            continue;
        }
        match check_manifest(
            db,
            (project, member, task, cfg),
            (subject, archives),
            id(&request["manifest_id"])?,
            manifests,
        )
        .await
        {
            Ok(mid) => {
                selected = Some(id(&request["id"])?.to_owned());
                tasks.push(json!({"task_id":member,"key":task["key"],"expected_revision":task["revision"],
                    "review_request_id":request["id"],"target_manifest_id":mid,"gate":request["gate"]}));
            }
            Err(Fault::Rule(code, _)) => {
                not_ready.push(unavailable(member, task, format!("target stale: {code}")));
            }
            Err(error) => return Err(error),
        }
    }
    Ok((tasks, not_ready))
}

async fn check_manifest<'a>(
    db: &mut PgConnection,
    (project, member, task, cfg): (&str, &str, &Value, &Value),
    (subject, archives): (&Subject<'_>, &review::Archives),
    target: &str,
    manifests: &'a HashMap<(String, String), Manifest>,
) -> Result<&'a str> {
    let manifest = manifests
        .get(&(member.to_owned(), target.to_owned()))
        .filter(|_| task["current_manifest_id"] == target)
        .ok_or_else(|| Fault::code("REVIEW_TARGET_MISMATCH"))?;
    let acceptance = task["acceptance_revision"].as_i64().unwrap_or(1);
    if acceptance != manifest.acceptance_revision {
        return Err(acceptance_revision_changed(
            acceptance,
            Some(manifest.acceptance_revision),
        ));
    }
    review::check_batch_review_target(
        db,
        (project, member, task.clone(), cfg.clone()),
        (subject, archives),
        manifest,
    )
    .await?;
    Ok(&manifest.id)
}

async fn requests_many(
    db: &mut PgConnection,
    project: &str,
    members: &[&str],
) -> Result<HashMap<String, Value>> {
    let rows: Vec<(String, Value)> = sqlx::query_as(
        "SELECT task_id::text,jsonb_agg(jsonb_build_object('id',id,'manifest_id',manifest_id,'gate',gate,'state',state) ORDER BY created_at,id) FROM checklist.review_requests WHERE project_id=$1 AND task_id=ANY($2::text[]) GROUP BY task_id",
    ).bind(project).bind(members).fetch_all(&mut *db).await?;
    Ok(rows.into_iter().collect())
}

async fn attach_contributors(
    db: &mut PgConnection,
    project: &str,
    tasks: &mut [Value],
) -> Result<()> {
    if tasks.is_empty() {
        return Ok(());
    }
    let ids: Vec<&str> = tasks
        .iter()
        .filter_map(|t| t["target_manifest_id"].as_str())
        .collect();
    let rows: Vec<(String, Vec<String>)> = sqlx::query_as(include_str!("contributors.sql"))
        .bind(project)
        .bind(&ids)
        .fetch_all(&mut *db)
        .await?;
    let by_manifest: HashMap<String, Vec<String>> = rows.into_iter().collect();
    for task in tasks {
        let mid = task["target_manifest_id"].as_str().unwrap_or_default();
        task["contributor_session_ids"] =
            json!(by_manifest.get(mid).map_or(&[][..], Vec::as_slice));
    }
    Ok(())
}
