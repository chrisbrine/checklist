use super::persist::{Note, append};
use super::*;

pub struct TriageTakeover<'a> {
    pub project: &'a str,
    pub triage: &'a str,
    pub recipient: &'a str,
    pub body: &'a str,
    pub details: Value,
}

/// Record the notice under the caller's project work fence. It goes to the
/// prior orchestrator's current inbox generation, which can be newer than
/// the one that orchestrated when that conversation enrolled again. An
/// undeliverable notice is retained in Triage history without routing it to
/// a new holder.
pub async fn triage_takeover_notice(
    db: &mut PgConnection,
    author: &checklist_store_projects::Actor,
    input: TriageTakeover<'_>,
) -> Result<TransactionWork<Value>, Fault> {
    let recipient = input.recipient;
    let mut route = routing::Route::default();
    if let Some(live) = routing::recipient(db, input.project, recipient).await? {
        route.add(live.target("prior_orchestrator", None));
    }
    let actor = Actor {
        principal: author.principal.clone(),
        session: Some(author.issuer.clone()),
        generation: Some(author.generation),
        proof: None,
        grant: None,
        kind: "worker",
    };
    let mut work = Write {
        project: input.project,
        actor,
        events: Vec::new(),
    };
    let message = append(
        db,
        &mut work,
        Note {
            body: input.body,
            task: None,
            triage: Some(input.triage),
            epic: None,
            kind: "note",
            audience: None,
            direction: false,
            reply_to: None,
            conversation: None,
            details: input.details,
            content_source: None,
        },
        route,
    )
    .await?;
    let status = if message["delivery_status"] == "queued" {
        "queued"
    } else {
        "saved_for_pickup"
    };
    Ok(work.done(json!({
        "message_id":message["id"],"recipient_session_id":recipient,
        "delivery_status":status,"deliveries":message["deliveries"],"native_push":false,
    })))
}
