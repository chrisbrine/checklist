use super::{
    persist::{self, Note},
    *,
};
use serde::Serialize;

#[derive(Deserialize, Serialize)]
struct TerminalNoteFence {
    project: String,
    task: String,
    session: String,
    generation: i64,
    grant: routing::ReplyGrant,
    triage: String,
}

pub async fn current(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<Value>, Fault> {
    let route = match routing::handlers(db, project, Some(task), None, Audience::Orchestrator, None)
        .await
    {
        Ok(route) => route,
        Err(Fault::Rule("TRIAGE_ORCHESTRATOR_REQUIRED" | "RECIPIENT_CHANGED", _)) => {
            return Ok(None);
        }
        Err(fault) => return Err(fault),
    };
    let Some(target) = route
        .targets
        .into_values()
        .find(|target| target.role == "triage_orchestrator")
    else {
        return Ok(None);
    };
    let fence = TerminalNoteFence {
        project: project.to_owned(),
        task: task.to_owned(),
        session: target.session,
        generation: target.generation,
        grant: target.grant,
        triage: target.triage.ok_or(Error::Conflict)?,
    };
    let value = serde_json::to_value(fence).map_err(|_| Error::Conflict)?;
    Ok(Some(value))
}

pub async fn append(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    body: &str,
    fence: Option<&Value>,
) -> Result<TransactionWork<String>, Fault> {
    let mut route = routing::Route::default();
    // A former orchestrator can receive the warning while its original receiving grant remains current.
    if let Some(fence) = fence.and_then(|value| TerminalNoteFence::deserialize(value).ok())
        && fence.project == project
        && fence.task == task
        && routing::check_delivery_recipient(
            db,
            project,
            &fence.session,
            fence.generation,
            fence.grant,
        )
        .await?
    {
        route.add(routing::Target {
            session: fence.session,
            display: String::new(),
            generation: fence.generation,
            role: "triage_orchestrator",
            attempt: None,
            grant: fence.grant,
            label: None,
            triage: Some(fence.triage),
            orchestration: None,
        });
    }
    route.pickup = route.targets.is_empty();
    let mut write = Write {
        project,
        actor: Actor::system(),
        events: Vec::new(),
    };
    let note = Note {
        body,
        task: Some(task),
        triage: None,
        epic: None,
        kind: "note",
        audience: Some(Audience::Orchestrator),
        direction: false,
        reply_to: None,
        conversation: None,
        details: json!({}),
        content_source: None,
    };
    let result = persist::append(db, &mut write, note, route).await?;
    let message = result["id"].as_str().ok_or(Error::Conflict)?.to_owned();
    Ok(write.done(message))
}
