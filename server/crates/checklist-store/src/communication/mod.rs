//! Communication writes run inside the admitted command transaction.
//! Read fragments use the registry's current, scoped snapshot.

mod designation;
mod destination;
mod mentions;
mod messages;
mod reads;
mod requests;
mod rich_content;
mod routing;

pub use designation::{Designation, current_designation, set_owner};
pub(crate) use designation::request_designation;
pub(crate) use destination::owner_note_destination;
pub use messages::{ProtectedMessage, append_protected, pickup};
pub(crate) use messages::{TerminalNotes, append_verdict, terminate_ticket_media};
pub use reads::{
    InboxBudget, ReceivedPage, ReceivedQuery, bounded_inbox, delivery_list, inbox, received,
    received_body, request_get,
};
pub use requests::InspectedAttachment;
pub(crate) use requests::ApprovalContext;
pub use rich_content::canonical_content;
pub(crate) use routing::{ReplyGrant, check_delivery_recipient};
pub use routing::pickup_actions;

use crate::{
    Error,
    admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork},
    events::EventDraft,
    identity::{Subject, VerifiedOwner},
    projects::{Fault, id, string},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub(crate) async fn recipient_generation(
    db: &mut PgConnection, project: &str, session: &str,
) -> Result<Option<i64>, Error> {
    let active: bool = sqlx::query_scalar("SELECT NOT archived FROM checklist.projects WHERE id=$1")
        .bind(project).fetch_one(&mut *db).await?;
    if !active {
        return Ok(None);
    }
    routing::recipient(db, project, session).await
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

#[derive(Clone)]
struct Actor {
    principal: String,
    session: Option<String>,
    generation: Option<i64>,
    proof: Option<Uuid>,
    grant: Option<routing::ReplyGrant>,
    kind: &'static str,
}

impl Actor {
    fn owner(owner: &VerifiedOwner) -> Self {
        Self {
            principal: owner.principal().to_owned(),
            session: None,
            generation: None,
            proof: Some(owner.proof_id()),
            grant: None,
            kind: "owner",
        }
    }

    fn system() -> Self {
        Self {
            principal: "system".into(),
            session: None,
            generation: None,
            proof: None,
            grant: None,
            kind: "system",
        }
    }

    fn origin(&self) -> &'static str {
        match self.kind {
            "owner" => "owner_verified",
            "worker" => "agent",
            _ => "system",
        }
    }

    fn worker(&self) -> Result<(&str, i64), Fault> {
        self.session
            .as_deref()
            .zip(self.generation)
            .ok_or_else(|| Fault::code("FORBIDDEN"))
    }

    fn event(
        &self,
        project: &str,
        entity: &str,
        draft: (&str, &str, i64),
        payload: Value,
    ) -> EventDraft {
        let (kind, family, revision) = draft;
        EventDraft {
            id: Uuid::new_v4(),
            project_id: Some(project.into()),
            entity_id: Some(entity.into()),
            actor: self.principal.clone(),
            kind: kind.into(),
            entity_kind: Some(family.into()),
            entity_revision: Some(revision),
            visibility: "project".into(),
            visibility_key: None,
            owner_proof_id: self.proof,
            payload,
        }
    }
}

struct Write<'a> {
    project: &'a str,
    actor: Actor,
    events: Vec<EventDraft>,
}

impl Write<'_> {
    fn emit(&mut self, entity: &str, kind: &str, family: &str, revision: i64, payload: Value) {
        self.events.push(
            self.actor
                .event(self.project, entity, (kind, family, revision), payload),
        );
    }

    fn done<T>(self, outcome: T) -> TransactionWork<T> {
        let mut work = TransactionWork::new(outcome);
        work.events = self.events;
        work
    }

    async fn settings_edit(&self, db: &mut PgConnection) -> Result<(), Fault> {
        let allowed: bool = sqlx::query_scalar(
            "SELECT agent_rule_changes='allowed' FROM checklist.projects WHERE id=$1 FOR SHARE",
        )
        .bind(self.project)
        .fetch_one(db)
        .await?;
        if self.actor.proof.is_some() || allowed {
            Ok(())
        } else {
            Err(Fault::code("FORBIDDEN"))
        }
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
pub(crate) async fn apply_with_approval(
    db: &mut PgConnection,
    method: &str,
    project: &str,
    args: &Value,
    author: Author<'_>,
    approval: Option<&ApprovalContext<'_>>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    crate::projects::lock_project_work(db, project).await?;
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
    let actor = match author {
        Author::Owner(owner) => Ok(Actor::owner(owner)),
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
    };
    let actor = match actor {
        Ok(actor) => actor,
        Err(error) => return Ok(TransactionWork::new(terminal(Err(error))?)),
    };
    let mut write = Write {
        project,
        actor,
        events: Vec::new(),
    };
    let result = match method {
        "message_mentions_prepare" => mentions::prepare(db, &write, args).await,
        "message_send" => messages::send(db, &mut write, args).await,
        "message_ack" => messages::ack(db, &mut write, args).await,
        "direction_waive" => messages::waive(db, &mut write, args).await,
        "human_request_create"
        | "human_request_revise"
        | "human_request_cancel"
        | "human_request_snooze"
        | "human_request_answer" => {
            requests::apply(db, &mut write, method, args, owner, approval).await
        }
        "orchestrator_designation_apply_answer" => {
            designation::apply_answer(db, &mut write, args).await
        }
        _ => Err(Fault::code("METHOD_NOT_FOUND")),
    };
    let result = terminal(result)?;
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
    Ok(write.done(result))
}

fn required_id<'a>(args: &'a Value, key: &str) -> Result<&'a str, Fault> {
    id(&args[key])
}

fn optional_id<'a>(args: &'a Value, key: &str) -> Result<Option<&'a str>, Fault> {
    args.get(key).map(id).transpose()
}

fn required_text<'a>(args: &'a Value, key: &str, max: usize) -> Result<&'a str, Fault> {
    string(&args[key], max, false)
}

fn optional_text<'a>(args: &'a Value, key: &str, max: usize) -> Result<Option<&'a str>, Fault> {
    args.get(key)
        .map(|value| string(value, max, true))
        .transpose()
}

fn flag(args: &Value, key: &str, fallback: bool) -> Result<bool, Fault> {
    args.get(key).map_or(Ok(fallback), |value| {
        value.as_bool().ok_or_else(|| Fault::code("INVALID_INPUT"))
    })
}

fn positive_string(value: &Value) -> Result<i64, Fault> {
    value
        .as_str()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| Fault::code("INVALID_INPUT"))
}

fn changed(code: &'static str, reason: &str) -> Fault {
    Fault::Rule(code, json!({"reason":reason}))
}
