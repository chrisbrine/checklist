use super::*;

pub(super) async fn inputs(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    subject: &Subject<'_>,
    archives: &crate::review::Archives,
) -> Result<Value> {
    let triage = id(&args["triage_id"])?;
    let group: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'key',key,'name',name,'revision',revision)
         FROM checklist.triages WHERE project_id=$1 AND id=$2",
    )
    .bind(project)
    .bind(triage)
    .fetch_optional(&mut *db)
    .await?
    .ok_or_else(|| Fault::code("NOT_FOUND"))?;
    let members: Vec<String> = sqlx::query_scalar(
        "SELECT task_id::text FROM checklist.triage_memberships WHERE project_id=$1 AND triage_id=$2
         AND exited_at IS NULL ORDER BY joined_at,id",
    ).bind(project).bind(triage).fetch_all(&mut *db).await?;
    let mut tasks = Vec::new();
    let mut not_ready = Vec::new();
    for member in members {
        let task = tickets::raw(db, project, &member).await?;
        let unavailable =
            |reason: String| json!({"task_id":member,"key":task["key"],"reason":reason});
        let requests: Vec<Value> = sqlx::query_scalar(
            "SELECT jsonb_build_object('id',id,'manifest_id',manifest_id,'gate',gate,'state',state)
             FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2 ORDER BY created_at,id",
        ).bind(project).bind(&member).fetch_all(&mut *db).await?;
        if !task["active_attempt_id"].is_null()
            || !task["active_verification_request_id"].is_null()
            || requests.iter().any(|request| {
                matches!(request["state"].as_str(), Some("active" | "human_pending"))
            })
        {
            not_ready.push(unavailable("review already claimed".into()));
            continue;
        }
        let open: Vec<_> = requests
            .iter()
            .filter(|request| request["state"] == "queued")
            .collect();
        if open.is_empty() {
            not_ready.push(unavailable("no open review request".into()));
            continue;
        }
        let mut work = super::super::Review::load(db, project, &member, actor(subject)).await?;
        work.archives = archives.clone();
        let mut selected: Option<String> = None;
        for request in open {
            if let Some(selected) = &selected {
                not_ready.push(unavailable(format!("batch_prepare accepts one request per task; chose oldest ready request {selected}, omitted {}",id(&request["id"])?)));
                continue;
            }
            if request["gate"] == "human_approval" {
                not_ready.push(unavailable(
                    "human approval requires the owner channel".into(),
                ));
                continue;
            }
            let manifest =
                match super::super::targets::load_manifest(db, &work, id(&request["manifest_id"])?)
                    .await
                {
                    Ok(manifest) => manifest,
                    Err(Fault::Rule(code, _)) => {
                        not_ready.push(unavailable(format!("target stale: {code}")));
                        continue;
                    }
                    Err(error) => return Err(error),
                };
            let contributors: Vec<String> = sqlx::query_scalar(
                "SELECT session_id::text FROM checklist.manifest_contributors WHERE project_id=$1 AND manifest_id=$2 AND session_id IS NOT NULL
                 UNION SELECT COALESCE(m.details->>'author_session_id',a.session_id::text)
                  FROM checklist.manifests m LEFT JOIN checklist.attempts a ON a.project_id=m.project_id AND a.id=m.attempt_id
                  WHERE m.project_id=$1 AND m.id=$2 AND COALESCE(m.details->>'author_session_id',a.session_id::text) IS NOT NULL ORDER BY 1",
            ).bind(project).bind(&manifest.id).fetch_all(&mut *db).await?;
            selected = Some(id(&request["id"])?.to_owned());
            tasks.push(json!({"task_id":member,"key":task["key"],"expected_revision":task["revision"],
                "review_request_id":request["id"],"target_manifest_id":manifest.id,"gate":request["gate"],
                "contributor_session_ids":contributors}));
        }
    }
    Ok(
        json!({"triage_id":triage,"triage_key":group["key"],"triage_name":group["name"],
        "triage_revision":group["revision"],"phase":"review","tasks":tasks,"not_ready":not_ready}),
    )
}

pub(super) async fn read(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
) -> Result<Value> {
    match method {
        "batch_get" => {
            let batch = load(db, project, id(&args["batch_id"])?).await?;
            self::project(db, &batch).await
        }
        "batch_list" => {
            let triage = args.get("triage_id").map(id).transpose()?;
            let ids: Vec<String> = sqlx::query_scalar(
                "SELECT id::text FROM checklist.batches WHERE project_id=$1
                 AND ($2::text IS NULL OR triage_id=$2) ORDER BY created_at,id",
            )
            .bind(project)
            .bind(triage)
            .fetch_all(&mut *db)
            .await?;
            let mut batches = Vec::with_capacity(ids.len());
            for batch in ids {
                let batch = load(db, project, &batch).await?;
                batches.push(self::project(db, &batch).await?);
            }
            Ok(json!({"batches":batches}))
        }
        _ => Err(Fault::code("UNSUPPORTED_METHOD")),
    }
}

pub(super) async fn project(db: &mut PgConnection, batch: &Value) -> Result<Value> {
    let mut result = batch.clone();
    result["outcomes"] = json!(outcomes(db, batch).await?);
    let dispatch = related(db, batch, "batch_claim").await?;
    let disposition = related(db, batch, "batch_disposition").await?;
    let history: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.attempts WHERE project_id=$1 AND details->>'batch_id'=$2)",
    ).bind(id(&batch["project_id"])?).bind(id(&batch["id"])?).fetch_one(&mut *db).await?;
    result["lifecycle"] = json!(if disposition.is_some() {
        "discarded"
    } else if dispatch.is_some() || history {
        "claimed"
    } else {
        "prepared"
    });
    result["dispatch"] = dispatch.unwrap_or(Value::Null);
    result["disposition"] = disposition.unwrap_or(Value::Null);
    Ok(result)
}

pub(super) async fn outcomes(db: &mut PgConnection, batch: &Value) -> Result<Vec<Value>> {
    let mut outcomes = Vec::new();
    for member in batch["members"].as_array().ok_or(Error::Conflict)? {
        outcomes.push(outcome(db, batch, member).await?);
    }
    Ok(outcomes)
}

async fn outcome(db: &mut PgConnection, batch: &Value, member: &Value) -> Result<Value> {
    let project = id(&batch["project_id"])?;
    let task_id = id(&member["task_id"])?;
    let task = tickets::raw(db, project, task_id).await?;
    let mut output = json!({"task_id":task_id,"task_revision":task["revision"],"key":task["key"],
        "title":task["title"],"state":"unclaimed","accepted":false,"completed":task["status_category"] == "done"});
    let attempt: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'state',state) FROM checklist.attempts
         WHERE project_id=$1 AND task_id=$2 AND details->>'batch_id'=$3
         AND details->>'batch_digest'=$4 AND phase=$5 ORDER BY started_at DESC NULLS LAST,id DESC LIMIT 1",
    ).bind(project).bind(task_id).bind(id(&batch["id"])?)
     .bind(string(&batch["digest"],64,false)?).bind(string(&batch["phase"],20,false)?)
     .fetch_optional(&mut *db).await?;
    let Some(attempt) = attempt else {
        return Ok(output);
    };
    output["attempt_id"] = attempt["id"].clone();
    if attempt["state"] == "active" {
        output["state"] = json!("active");
        return Ok(output);
    }
    let manifest: Option<Value> = if batch["phase"] == "review" {
        sqlx::query_scalar(
            "SELECT details || jsonb_build_object('id',id,'acceptance_revision',acceptance_revision)
             FROM checklist.manifests WHERE project_id=$1 AND task_id=$2 AND id=$3",
        ).bind(project).bind(task_id).bind(id(&member["target_manifest_id"])?)
         .fetch_optional(&mut *db).await?
    } else {
        sqlx::query_scalar(
            "SELECT details || jsonb_build_object('id',id,'acceptance_revision',acceptance_revision)
             FROM checklist.manifests WHERE project_id=$1 AND task_id=$2 AND attempt_id=$3
             ORDER BY created_at DESC,id DESC LIMIT 1",
        ).bind(project).bind(task_id).bind(id(&attempt["id"])?)
         .fetch_optional(&mut *db).await?
    };
    let Some(manifest) = manifest else {
        output["state"] = json!("remaining");
        return Ok(output);
    };
    output["target_manifest_id"] = manifest["id"].clone();
    let Some(gates) = manifest["required_gates"].as_array() else {
        output["state"] = json!("stale");
        return Ok(output);
    };
    let gates = gates
        .iter()
        .map(|gate| string(gate, 200, false))
        .collect::<Result<Vec<_>>>()?;
    let requests: Vec<Value> = sqlx::query_scalar(
        "SELECT details || jsonb_build_object('gate',gate,'state',state,'revision',revision,'id',id)
         FROM checklist.review_requests WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3 ORDER BY created_at,id",
    ).bind(project).bind(task_id).bind(id(&manifest["id"])?)
     .fetch_all(&mut *db).await?;
    // Only the latest request of each gate decides the retained exact target.
    let mut latest = std::collections::BTreeMap::new();
    for request in requests {
        latest.insert(string(&request["gate"], 200, false)?.to_owned(), request);
    }
    if gates
        .iter()
        .filter_map(|gate| latest.get(*gate))
        .any(|request| matches!(request["state"].as_str(), Some("reject" | "rejected")))
    {
        output["state"] = json!("failed");
        return Ok(output);
    }
    if gates
        .iter()
        .filter_map(|gate| latest.get(*gate))
        .any(|request| request["state"] == "evidence_requested")
    {
        output["state"] = json!("evidence_requested");
        return Ok(output);
    }
    let revision = task
        .get("acceptance_revision")
        .cloned()
        .unwrap_or_else(|| json!(1));
    if task["current_manifest_id"] != manifest["id"] || manifest["acceptance_revision"] != revision
    {
        output["state"] = json!("stale");
        return Ok(output);
    }
    let accepted = match super::super::verdicts::accepted_verdicts(
        db,
        project,
        task_id,
        id(&manifest["id"])?,
        integer(&revision)?,
    )
    .await
    {
        Ok(accepted) => accepted,
        Err(Fault::Rule(_, _)) => {
            output["state"] = json!("stale");
            return Ok(output);
        }
        Err(error) => return Err(error),
    };
    if accepted.len() != gates.len() {
        output["state"] = json!("remaining");
        return Ok(output);
    }
    let blocks: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.findings WHERE project_id=$1 AND task_id=$2
         AND state='open' AND severity<>'advice')",
    )
    .bind(project)
    .bind(task_id)
    .fetch_one(&mut *db)
    .await?;
    if blocks {
        output["state"] = json!("failed");
        return Ok(output);
    }
    output["accepted"] = json!(true);
    output["accepted_verdict_ids"] = json!(accepted);
    output["acceptance_label"] = json!(if gates.is_empty() {
        "No review required"
    } else {
        "All required reviews accepted"
    });
    let waived: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.workflow_records WHERE project_id=$1 AND task_id=$2
         AND family='finding_resolution' AND state='waived')",
    )
    .bind(project)
    .bind(task_id)
    .fetch_one(&mut *db)
    .await?;
    if waived {
        output["acceptance_label"] = json!("Accepted with owner-waived findings");
    }
    output["state"] = json!(if output["completed"] == true {
        "completed"
    } else {
        "accepted"
    });
    if let Some(hold) = task.get("release_hold") {
        output["release_hold"] = hold.clone();
    }
    Ok(output)
}
