use super::{persist, *};
use checklist_store_projects::ReadError;

/// Save the system outcome of a health reply within the locked work transaction.
pub async fn append(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    body: &str,
    replier: &str,
) -> Result<TransactionWork<Value>, ReadError> {
    let mut route = match routing::handlers(
        db,
        project,
        Some(task),
        None,
        Audience::Orchestrator,
        Some(replier),
    )
    .await
    {
        Ok(route) => route,
        Err(Fault::Rule("TRIAGE_ORCHESTRATOR_REQUIRED" | "RECIPIENT_CHANGED", _)) => {
            routing::Route::default()
        }
        Err(fault) => return Err(write_error(fault)),
    };
    route.pickup = false;
    let mut write = Write {
        project,
        actor: Actor::system(),
        events: Vec::new(),
    };
    let note = persist::Note {
        body,
        task: Some(task),
        triage: None,
        epic: None,
        kind: "note",
        audience: Some(Audience::Orchestrator),
        direction: false,
        reply_to: None,
        conversation: None,
        details: json!({"protected_notice":ProtectedNotice::WorkHealth.wire()}),
        content_source: None,
    };
    let value = persist::append(db, &mut write, note, route)
        .await
        .map_err(write_error)?;
    Ok(write.done(value))
}

// The health request has already been updated, so a write failure must roll back.
fn write_error(fault: Fault) -> ReadError {
    match fault {
        Fault::Store(error) => error.into(),
        Fault::Rule(..) => Error::Conflict.into(),
    }
}
