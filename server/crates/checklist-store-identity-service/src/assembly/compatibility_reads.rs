use super::*;
use checklist_store_projects::ReadError;

impl ReadContext<'_> {
    pub async fn compatibility_read(
        &self,
        access: &str,
        project: Option<&str>,
        method: &'static str,
        args: &Value,
    ) -> Result<Value, ReadError> {
        let audience = audience(access)?;
        let owner = audience == Audience::Owner;
        let (mut tx, subject) = self.scoped_snapshot(access, audience).await?;
        compatibility_grant(&mut tx, &subject, project, method).await?;
        let data = match method {
            "diagnostics_summary" => diagnostics(&mut tx, project).await?,
            "source_execution_get" => {
                let execution = args["execution_id"].as_str().ok_or(Error::InvalidInput)?;
                source_execution(
                    &mut tx,
                    project.ok_or(Error::InvalidInput)?,
                    execution,
                    owner,
                )
                .await?
            }
            _ => return Err(Error::NotFound.into()),
        };
        tx.commit().await?;
        Ok(data)
    }
}

async fn compatibility_grant(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: Option<&str>,
    method: &'static str,
) -> Result<(), Error> {
    if subject.audience == Audience::Owner {
        if method == "diagnostics_summary" && project.is_some() {
            return Err(Error::InvalidInput);
        }
        grants(db, subject, project, None).await?;
        return Ok(());
    }
    let project = project.ok_or(Error::InvalidInput)?;
    require_agent_read(db, subject, project, method).await?;
    if method == "diagnostics_summary" {
        let allowed: bool = sqlx::query_scalar(
            "SELECT agent_rule_changes='allowed' FROM checklist.projects WHERE id=$1",
        )
        .bind(project)
        .fetch_one(db)
        .await?;
        if !allowed {
            return Err(Error::Unauthorized);
        }
    }
    Ok(())
}

async fn require_agent_read(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: &str,
    method: &'static str,
) -> Result<(), Error> {
    for action in compatibility_actions(method) {
        match grants(db, subject, Some(project), Some(action)).await {
            Ok(rows) if !rows.is_empty() => return Ok(()),
            Ok(_) | Err(Error::Unauthorized) => (),
            Err(error) => return Err(error),
        }
    }
    Err(Error::Unauthorized)
}

fn compatibility_actions(method: &'static str) -> Vec<AgentAction> {
    let roles: &[&str] = match method {
        "source_execution_get" => &["worker", "reviewer"],
        "diagnostics_summary" => &["worker"],
        _ => &[],
    };
    roles
        .iter()
        .map(|&role| AgentAction {
            role,
            method,
            capability: method,
            permission: Permission::Read,
        })
        .collect()
}

async fn source_execution(
    db: &mut PgConnection,
    project: &str,
    execution: &str,
    owner: bool,
) -> Result<Value, Error> {
    let record: Option<Value> = sqlx::query_scalar(
        "SELECT details || jsonb_build_object('id',id,'project_id',project_id,'revision',revision,
          'task_id',task_id,'state',state,'created_at',created_at) FROM checklist.workflow_records
         WHERE project_id=$1 AND id=$2 AND family='source_execution'",
    )
    .bind(project)
    .bind(execution)
    .fetch_optional(db)
    .await?;
    Ok(project_execution(record.ok_or(Error::NotFound)?, owner))
}

fn project_execution(mut record: Value, owner: bool) -> Value {
    if !owner && let Some(fields) = record.as_object_mut() {
        fields.remove("output_path");
        fields.remove("working_directory");
    }
    record
}

async fn table_counts(
    db: &mut PgConnection,
    project: Option<&str>,
) -> Result<serde_json::Map<String, Value>, Error> {
    let counts: Value = sqlx::query_scalar(
        "SELECT jsonb_build_object(
         'task',(SELECT count(*) FROM checklist.tickets WHERE $1::text IS NULL OR project_id=$1),
         'status',(SELECT count(*) FROM checklist.statuses WHERE $1::text IS NULL OR project_id=$1),
         'tag',(SELECT count(*) FROM checklist.tags WHERE $1::text IS NULL OR project_id=$1),
         'epic',(SELECT count(*) FROM checklist.epics WHERE $1::text IS NULL OR project_id=$1),
         'triage',(SELECT count(*) FROM checklist.triages WHERE $1::text IS NULL OR project_id=$1),
         'attempt',(SELECT count(*) FROM checklist.attempts WHERE $1::text IS NULL OR project_id=$1),
         'relation',(SELECT count(*) FROM checklist.relations WHERE $1::text IS NULL OR project_id=$1),
         'event',(SELECT count(*) FROM checklist.events WHERE $1::text IS NULL OR project_id=$1),
         'batch',(SELECT count(*) FROM checklist.batches WHERE $1::text IS NULL OR project_id=$1),
         'manifest',(SELECT count(*) FROM checklist.manifests WHERE $1::text IS NULL OR project_id=$1),
         'review_request',(SELECT count(*) FROM checklist.review_requests WHERE $1::text IS NULL OR project_id=$1),
         'review',(SELECT count(*) FROM checklist.reviews WHERE $1::text IS NULL OR project_id=$1),
         'finding',(SELECT count(*) FROM checklist.findings WHERE $1::text IS NULL OR project_id=$1),
         'request',(SELECT count(*) FROM checklist.human_requests WHERE $1::text IS NULL OR project_id=$1),
         'message',(SELECT count(*) FROM checklist.messages WHERE $1::text IS NULL OR project_id=$1),
         'attachment',(SELECT count(*) FROM checklist.attachments WHERE $1::text IS NULL OR project_id=$1),
         'session',CASE WHEN $1::text IS NULL THEN (SELECT count(*) FROM checklist.sessions)
             ELSE (SELECT count(*) FROM checklist.session_projects WHERE project_id=$1) END)",
    )
    .bind(project)
    .fetch_one(db)
    .await?;
    match counts {
        Value::Object(counts) => Ok(counts),
        _ => Err(Error::Conflict),
    }
}

async fn diagnostics(db: &mut PgConnection, project: Option<&str>) -> Result<Value, Error> {
    let mut counts = table_counts(db, project).await?;
    let project_count: i64 = sqlx::query_scalar(
        "SELECT count(*)::bigint FROM checklist.projects WHERE ($1::text IS NULL OR id=$1)",
    )
    .bind(project)
    .fetch_one(&mut *db)
    .await?;
    counts.insert("project".into(), json!(project_count));
    let families: Vec<(String, i64)> = sqlx::query_as(
        "SELECT family,count(*)::bigint FROM (
          SELECT family FROM checklist.workflow_records WHERE ($1::text IS NULL OR project_id=$1)
          UNION ALL SELECT family FROM checklist.media_records WHERE ($1::text IS NULL OR project_id=$1)
         ) records GROUP BY family",
    ).bind(project).fetch_all(&mut *db).await?;
    add_family_counts(&mut counts, families);
    if project.is_none() {
        let count: i64 = sqlx::query_scalar("SELECT count(*)::bigint FROM checklist.commands")
            .fetch_one(&mut *db)
            .await?;
        counts.insert("command_receipt".into(), json!(count));
    }
    let observed_at: String = sqlx::query_scalar("SELECT to_char(statement_timestamp() AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')")
        .fetch_one(db).await?;
    Ok(
        json!({"schema_version":1,"observed_at":observed_at,"record_counts":counts,
        "service":{"version":env!("CARGO_PKG_VERSION"),"build_id":"development","build_number":0,"state":"responsive"}}),
    )
}

fn add_family_counts(counts: &mut serde_json::Map<String, Value>, families: Vec<(String, i64)>) {
    const LABELS: &[&str] = &[
        "message",
        "request",
        "attachment",
        "review",
        "review_request",
        "finding",
        "finding_resolution",
        "manifest",
        "source_capture",
        "source_execution",
        "checkpoint",
        "direction_disposition",
        "task_alias",
        "policy_revision",
        "taxonomy_revision",
        "project_context_revision",
        "batch_disposition",
        "storage_hold",
        "cleanup_preview",
        "handoff",
        "delegation",
        "media_review_type",
        "media_review_type_revision",
        "media_round",
        "media_review_context",
        "media_context_attention",
        "media_item",
        "media_candidate",
        "media_item_target",
        "media_round_manifest",
        "media_suggestion",
        "media_decision",
    ];
    for &label in LABELS.iter().chain(&["other"]) {
        counts.entry(label.to_owned()).or_insert_with(|| json!(0));
    }
    for (family, count) in families {
        let label = if LABELS.contains(&family.as_str()) {
            family.as_str()
        } else {
            "other"
        };
        let previous = counts.get(label).and_then(Value::as_i64).unwrap_or(0);
        counts.insert(label.into(), json!(previous + count));
    }
}

#[cfg(test)]
mod tests;
