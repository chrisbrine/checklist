//! Communication writes run inside the admitted command transaction.
//! Read fragments use the registry's current, scoped snapshot.

mod designation;
mod host_notices;
use checklist_store_communication::messages;
mod reads;
mod requests;
use checklist_store_communication::{
    input::{changed, flag, optional_id, optional_text, required_id, required_text},
    mentions, rich_content,
    write::{Actor, Write},
};
use checklist_store_routing::routing;

pub use checklist_store_communication::destination::owner_note_destination;
pub use checklist_store_routing::designation::Designation;
pub use checklist_store_routing::designation::request_designation;
pub use designation::{current_designation, designation_view, set_owner};
pub use host_notices::{admit_route_conflict, service_project_reads};
pub use messages::{NativeRefusalNotice, native_refusal_notice};

pub use reads::{
    InboxBudget, InboxPageInput, InboxQuery, InboxSelection, PendingSelection, ReceivedPage,
    ReceivedQuery, attach_pending_notes, bounded_inbox, delivery_list, inbox, pending_notes,
    pending_notes_unavailable, received, received_body, request_get,
};
pub use requests::{ApprovalContext, InspectedAttachment, prepare_agent_request_view};
pub use rich_content::canonical_content;
pub use routing::{PICKUP_ROLES, ReplyGrant, check_delivery_recipient};

use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use checklist_store_identity::{CredentialIdentity as Subject, owner::VerifiedOwner};
use checklist_store_projects::Fault;
use checklist_store_review_mutations::review::DirectionProof;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub async fn recipient_generation(
    db: &mut PgConnection,
    project: &str,
    session: &str,
) -> Result<Option<i64>, Error> {
    let active: bool =
        sqlx::query_scalar("SELECT NOT archived FROM checklist.projects WHERE id=$1")
            .bind(project)
            .fetch_one(&mut *db)
            .await?;
    if !active {
        return Ok(None);
    }
    routing::recipient(db, project, session)
        .await
        .map(|recipient| recipient.map(|recipient| recipient.generation))
        .map_err(|error| match error {
            Fault::Store(error) => error,
            Fault::Rule(..) => Error::Conflict,
        })
}

pub enum Author<'a> {
    Worker(&'a str),
    /// Supplied by scoped admission when the worker uses the installation-wide grant.
    DesignatedWorker(&'a Subject),
    Owner(&'a VerifiedOwner),
}

fn owner_actor(owner: &VerifiedOwner) -> Actor {
    Actor {
        principal: owner.principal().to_owned(),
        session: None,
        generation: None,
        proof: Some(owner.proof_id()),
        grant: None,
        kind: "owner",
    }
}

fn terminal(result: Result<Value, Fault>) -> Result<CommandOutcome, Error> {
    let terminal = match result {
        Ok(value) => Terminal::Success(ReceiptBody::Inline(value)),
        Err(Fault::Rule(code, details)) => Terminal::Failure {
            code: code.into(),
            body: Some(ReceiptBody::Inline(details)),
        },
        Err(Fault::Store(error)) => return Err(error),
    };
    Ok(CommandOutcome::Complete(terminal))
}

/// The 5A path supplies a VerifiedOwner or the authenticated issuer ID.
/// Terminal refusals roll back the entire callback through command admission.
/// A rich note's normalized `content` argument is the canonical companion text.
pub async fn apply(
    db: &mut PgConnection,
    method: &str,
    project: &str,
    args: &Value,
    author: Author<'_>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    apply_with_approval(db, method, project, args, author, None).await
}

/// The assembled communication path supplies the prepared inspection proofs.
/// The component path refuses a protected gate.
pub async fn apply_with_approval(
    db: &mut PgConnection,
    method: &str,
    project: &str,
    args: &Value,
    author: Author<'_>,
    approval: Option<&ApprovalContext<'_>>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    checklist_store_core::lock_project_work(db, project).await?;
    let archived: bool = sqlx::query_scalar("SELECT archived FROM checklist.projects WHERE id=$1")
        .bind(project)
        .fetch_one(&mut *db)
        .await?;
    let owner = match &author {
        Author::Owner(owner) => Some(*owner),
        Author::Worker(_) | Author::DesignatedWorker(_) => None,
    };
    let result = if archived
        && method == "message_send"
        && args.get("expected_recipient_generation").is_some()
    {
        Some(terminal(Err(Fault::code("FORBIDDEN")))?)
    } else {
        None
    };
    if let Some(result) = result {
        return Ok(TransactionWork::new(result));
    }
    let actor = resolve_actor(db, project, method, archived, author).await;
    let actor = match actor {
        Ok(actor) => actor,
        Err(error) => return Ok(TransactionWork::new(terminal(Err(error))?)),
    };
    let resolved = match checklist_store_projects::keys::resolve_args(db, project, args).await {
        Ok(resolved) => resolved,
        Err(fault) => return Ok(TransactionWork::new(terminal(Err(fault))?)),
    };
    let args = &resolved;
    let mut write = Write {
        project,
        actor,
        events: Vec::new(),
    };
    let result = dispatch_write(db, &mut write, method, args, owner, approval).await;
    let result = terminal(result)?;
    let result = rich_result(db, result, method, args).await?;
    Ok(write.done(result))
}

async fn dispatch_write(
    db: &mut PgConnection,
    write: &mut Write<'_>,
    method: &str,
    args: &Value,
    owner: Option<&VerifiedOwner>,
    approval: Option<&ApprovalContext<'_>>,
) -> Result<Value, Fault> {
    match method {
        "message_mentions_prepare" => mentions::prepare(db, write, args).await,
        "wait_notice_prepare" => checklist_store_communication::wait_notices::prepare(db, write, args).await,
        "wait_notice_send" => checklist_store_communication::wait_notices::send(db, write, args).await,
        "message_send" => messages::send(db, write, args).await,
        "message_ack" => messages::ack(db, write, args).await,
        "direction_waive" => waive(db, write, args).await,
        "human_request_create"
        | "human_request_revise"
        | "human_request_cancel"
        | "human_request_snooze"
        | "human_request_answer" => requests::apply(db, write, method, args, owner, approval).await,
        "orchestrator_designation_apply_answer" => designation::apply_answer(db, write, args).await,
        _ => Err(Fault::code("METHOD_NOT_FOUND")),
    }
}

async fn resolve_actor(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    archived: bool,
    author: Author<'_>,
) -> Result<Actor, Fault> {
    match author {
        Author::Owner(owner) => Ok(owner_actor(owner)),
        Author::DesignatedWorker(subject) => designation::worker(db, subject, method).await,
        Author::Worker(session) if !archived => routing::live_session(db, project, session, None)
            .await
            .map(|row| {
                row.map(|r| Actor {
                    grant: Some(r.grant()),
                    principal: r.principal,
                    session: Some(r.session_id),
                    generation: Some(r.generation),
                    proof: None,
                    kind: "worker",
                })
            })
            .and_then(|actor| actor.ok_or_else(|| Fault::code("FORBIDDEN"))),
        Author::Worker(_) => Err(Fault::code("FORBIDDEN")),
    }
}

async fn rich_result(
    db: &mut PgConnection,
    result: CommandOutcome,
    method: &str,
    args: &Value,
) -> Result<CommandOutcome, Error> {
    let result = match (result, method, args["content"].as_str()) {
        (
            CommandOutcome::Complete(Terminal::Success(ReceiptBody::Inline(message))),
            "message_send",
            Some(content),
        ) => CommandOutcome::Complete(Terminal::Success(
            messages::rich_receipt(db, message, content).await?,
        )),
        (result, _, _) => result,
    };
    Ok(result)
}

/// A waiver needs its revision and reason before the direction is loaded.
async fn waive(db: &mut PgConnection, write: &mut Write<'_>, args: &Value) -> Result<Value, Fault> {
    checklist_store_projects::require_arguments(args, &["expected_revision", "reason"])?;
    messages::waive(db, write, args).await
}
