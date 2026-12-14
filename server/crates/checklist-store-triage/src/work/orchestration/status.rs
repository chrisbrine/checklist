use super::{Actor, Current, Error, Fault, current, native_binding::NativeBinding};
use serde_json::{Value, json};
use sqlx::PgConnection;

/// Observe the caller's Triage and show the same recovery checks used for resume.
pub async fn caller_orchestration(
    db: &mut PgConnection,
    project: &str,
    actor: &Actor,
    can_resume: bool,
) -> Result<Value, Error> {
    let data: Option<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('triage_id',t.id,'key',t.key,'name',t.name,'expected_revision',t.revision)
         FROM checklist.triage_orchestrations o JOIN checklist.triages t
           ON (t.project_id,t.id)=(o.project_id,o.triage_id)
         WHERE o.project_id=$1 AND o.session_id=$2 AND o.ended_at IS NULL AND o.state='active' AND NOT t.archived",
    ).bind(project).bind(&actor.issuer).fetch_optional(&mut *db).await?;
    let Some(mut data) = data else {
        return Ok(Value::Null);
    };
    let triage = data["triage_id"].as_str().ok_or(Error::Conflict)?;
    let previous = current(db, project, triage).await?.ok_or(Error::Conflict)?;
    if previous.held_by(actor) {
        data["orchestration_connection"] = json!("current");
        return Ok(data);
    }
    let resumable = can_resume && can_rebind(db, project, actor, &previous).await?;
    data["orchestration_connection"] = json!("recovery_required");
    data["resume_available"] = json!(resumable);
    data["resume_command"] = json!(resumable.then(|| json!({"method":"triage_orchestrate",
        "arguments":{"project_id":project,"triage_id":data["triage_id"],"expected_revision":data["expected_revision"],
        "action":"resume","reason":"Resume the same verified native conversation"}})));
    data["recovery_step"] = json!(if resumable {
        "Run resume_command without command_id on a fresh MCP write so the broker obtains a server-issued ID; if a reply is lost, check command_status and reuse the original command_id only with identical arguments."
    } else {
        "A verified resumption is unavailable. The owner may finish the Triage, or another eligible conversation may take it over."
    });
    Ok(data)
}

async fn can_rebind(
    db: &mut PgConnection,
    project: &str,
    actor: &Actor,
    previous: &Current,
) -> Result<bool, Error> {
    if !previous.verified_rebind(actor) {
        return Ok(false);
    }
    let policy = checklist_store_projects::project(db, project).await?;
    match NativeBinding::read(db, project, actor, &policy, false).await {
        Ok(binding) => Ok(binding.matches(previous)),
        Err(Fault::Rule(_, _)) => Ok(false),
        Err(Fault::Store(error)) => Err(error),
    }
}
