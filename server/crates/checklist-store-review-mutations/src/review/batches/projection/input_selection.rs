use super::*;
pub(super) async fn select(
    db: &mut PgConnection,
    work: &crate::review::Review<'_>,
    task: &Value,
    member: &str,
    open: Vec<&Value>,
) -> Result<(Vec<Value>, Vec<Value>)> {
    let project = work.project;
    let unavailable = |reason: String| json!({"task_id":member,"key":task["key"],"reason":reason});
    let mut tasks = Vec::new();
    let mut not_ready = Vec::new();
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
            match crate::review::targets::load_manifest(db, work, id(&request["manifest_id"])?)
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

    Ok((tasks, not_ready))
}
