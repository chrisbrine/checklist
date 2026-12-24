use super::{Actor, Current, Error, Fault, current, native_binding::NativeBinding};
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
struct CallerTriageRow {
    triage_id: String,
    key: String,
    name: String,
    expected_revision: i64,
    orchestration_id: String,
    earlier_session_id: String,
    is_earlier: bool,
}

/// Observe the caller's Triage and show the same recovery checks used for resume,
/// or notice when the caller's verified conversation still holds a Triage under an
/// earlier session (CL-821), in a single SQL lookup so `service_info` stays within
/// its query-count budget.
pub async fn caller_orchestration(
    db: &mut PgConnection,
    project: &str,
    actor: &Actor,
    can_resume: bool,
) -> Result<Value, Error> {
    let check_earlier = actor.proof.is_none() && actor.generation > 0;
    let row: Option<CallerTriageRow> = sqlx::query_as(include_str!("caller_triage.sql"))
        .bind(project)
        .bind(&actor.issuer)
        .bind(check_earlier)
        .fetch_optional(&mut *db)
        .await?;
    let Some(row) = row else {
        return Ok(Value::Null);
    };
    if row.is_earlier {
        let takeover_available = can_resume && can_orchestrate(db, project, actor).await?;
        return Ok(format_earlier_session(project, row, takeover_available));
    }
    let mut data = json!({
        "triage_id": row.triage_id,
        "key": row.key,
        "name": row.name,
        "expected_revision": row.expected_revision,
    });
    let previous = current(db, project, &row.triage_id)
        .await?
        .ok_or(Error::Conflict)?;
    if previous.held_by(actor) {
        return active_connection_status(db, project, actor, data).await;
    }
    populate_same_session_recovery(db, project, actor, can_resume, &previous, &mut data).await?;
    Ok(data)
}

async fn active_connection_status(
    db: &mut PgConnection,
    project: &str,
    actor: &Actor,
    mut data: Value,
) -> Result<Value, Error> {
    let superseded: bool = sqlx::query_scalar(include_str!("newer_session.sql"))
        .bind(project)
        .bind(&actor.issuer)
        .fetch_one(&mut *db)
        .await?;
    if !superseded {
        data["orchestration_connection"] = json!("current");
        return Ok(data);
    }
    data["orchestration_connection"] = json!("recovery_required");
    data["superseded_by_newer_session"] = json!(true);
    data["resume_available"] = json!(false);
    data["resume_command"] = Value::Null;
    data["recovery_step"] = json!(
        "A newer live session of this verified conversation exists; take over the Triage from that newer session with triage_orchestrate action=takeover and a reason."
    );
    Ok(data)
}

async fn populate_same_session_recovery(
    db: &mut PgConnection,
    project: &str,
    actor: &Actor,
    can_resume: bool,
    previous: &Current,
    data: &mut Value,
) -> Result<(), Error> {
    let resumable = can_resume && can_rebind(db, project, actor, previous).await?;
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
    Ok(())
}

fn format_earlier_session(
    project: &str,
    earlier: CallerTriageRow,
    takeover_available: bool,
) -> Value {
    let reason = format!(
        "Same verified native conversation continuing Triage {} from earlier session {}",
        earlier.key, earlier.earlier_session_id
    );
    let takeover_command = takeover_available.then(|| {
        json!({
            "method": "triage_orchestrate",
            "arguments": {
                "project_id": project,
                "triage_id": earlier.triage_id,
                "expected_revision": earlier.expected_revision,
                "action": "takeover",
                "reason": reason
            }
        })
    });
    let notice = format!(
        "This verified conversation still holds active Triage {} \"{}\" under earlier session {}. \
         Authority has not moved; run takeover_command (triage_orchestrate action=takeover) with a reason to take it over.",
        earlier.key, earlier.name, earlier.earlier_session_id
    );
    let recovery_step = if takeover_available {
        format!(
            "Run takeover_command without command_id on a fresh MCP write so the broker obtains a server-issued ID to take over Triage {} from your earlier session {}. action=resume applies only to the same session ID (CL-780); no authority moves until takeover succeeds.",
            earlier.key, earlier.earlier_session_id
        )
    } else {
        "This session cannot call triage_orchestrate for this project. Inspect grants or ask the owner to finish or transfer the Triage."
            .to_owned()
    };
    json!({
        "triage_id": earlier.triage_id,
        "key": earlier.key,
        "name": earlier.name,
        "title": earlier.name,
        "expected_revision": earlier.expected_revision,
        "orchestration_id": earlier.orchestration_id,
        "orchestration_connection": "earlier_session",
        "held_by_earlier_session": true,
        "earlier_session_id": earlier.earlier_session_id,
        "resume_available": false,
        "takeover_available": takeover_available,
        "takeover_command": takeover_command,
        "notice": notice,
        "recovery_step": recovery_step
    })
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

async fn can_orchestrate(
    db: &mut PgConnection,
    project: &str,
    actor: &Actor,
) -> Result<bool, Error> {
    let policy = checklist_store_projects::project(db, project).await?;
    match NativeBinding::read(db, project, actor, &policy, false).await {
        Ok(_) => Ok(true),
        Err(Fault::Rule(_, _)) => Ok(false),
        Err(Fault::Store(error)) => Err(error),
    }
}
