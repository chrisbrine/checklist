mod actionable;
mod actionable_sql;
use checklist_domain::communication::inbox_generation_guard as generation_guard;
mod inbox_cursor;
mod inbox_page;
mod inbox_projects;
mod native_recovery;
mod pending_notes;
mod phases;
mod pointer;
mod received;
mod resume_guidance;
use super::{routing, *};
use checklist_domain::{
    communication::{delivery_timeline::zero_copy_timeline, explicitly_received, preview},
    identity::{Audience, Digest},
};
use checklist_store_communication::records::{
    ACTIVE_DELIVERY_FIELDS, DELIVERY_FIELDS, MESSAGE_FIELDS, MESSAGE_JOINS, MESSAGE_SUBJECT,
    SUBJECT_JOINS, closed_status, raw_message, route_receipt,
};
use checklist_store_identity::CredentialIdentity as Subject;
use checklist_store_projects::{ReadError, ResourceView};
use futures_util::TryStreamExt;
pub(super) use native_recovery::native_recovery;
pub use pending_notes::{
    PendingSelection, attach_pending_notes, pending_notes, pending_notes_unavailable,
};
pub use received::{ReceivedPage, ReceivedQuery, received, received_body};
use serde::Serialize;
use serde_json::value::RawValue;

/// The 3I registry authorizes the exact project and participant, then calls this projection.
pub async fn delivery_list(
    db: &mut PgConnection,
    project: &str,
    id: &str,
    task: Option<&str>,
    triage: Option<&str>,
    caller: &Subject,
) -> Result<Value, ReadError> {
    let (message_task, message_triage, conversation, created_at, pickup_pending): (
        Option<String>,
        Option<String>,
        Option<String>,
        Value,
        bool,
    ) = sqlx::query_as(
        "SELECT m.task_id::text,m.triage_id::text,m.conversation_id::text,to_jsonb(m.created_at),m.pickup_pending
         FROM checklist.messages m LEFT JOIN checklist.tickets t
           ON t.project_id=m.project_id AND t.id=m.task_id
         WHERE m.project_id=$1 AND m.id=$2 AND NOT COALESCE(t.purged,false)",
    )
    .bind(project)
    .bind(id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    let (subject, selected, scoped) = match (task, triage) {
        (Some(task), None) => ("task_id", task, message_task.as_deref()),
        (None, Some(triage)) if message_task.is_none() => {
            ("triage_id", triage, message_triage.as_deref())
        }
        _ => return Err(Error::InvalidInput.into()),
    };
    if scoped != Some(selected) || !matches!(caller.audience, Audience::Owner | Audience::Agent) {
        return Err(Error::NotFound.into());
    }
    if let Some(conversation) = conversation.as_deref()
        && caller.audience != Audience::Owner
        && !exact_participant(
            db,
            project,
            conversation,
            caller.id.as_str(),
            caller.generation,
        )
        .await?
    {
        return Err(Error::NotFound.into());
    }
    let deliveries = phases::deliveries(db, project, id).await?;
    Ok(delivery_list_body(
        id,
        (subject, selected),
        deliveries,
        (pickup_pending, created_at),
    ))
}

fn delivery_list_body(
    id: &str,
    (subject, selected): (&str, &str),
    deliveries: Vec<Value>,
    (pickup_pending, created_at): (bool, Value),
) -> Value {
    let mut data = json!({"message_id": id, "deliveries": deliveries});
    data[subject] = json!(selected);
    if data["deliveries"].as_array().is_some_and(Vec::is_empty) {
        data["delivery_status"] = json!(if pickup_pending {
            "saved_for_pickup"
        } else {
            "history_only"
        });
        data["timeline"] = json!(zero_copy_timeline(pickup_pending, &created_at));
        data["created_at"] = created_at;
    }
    data
}

async fn exact_participant(
    db: &mut PgConnection,
    project: &str,
    conversation: &str,
    session: &str,
    generation: i64,
) -> Result<bool, Error> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM checklist.conversation_participants
          WHERE project_id=$1 AND conversation_id=$2 AND session_id=$3 AND generation=$4)",
    )
    .bind(project)
    .bind(conversation)
    .bind(session)
    .bind(generation)
    .fetch_one(db)
    .await?)
}

/// The allowed encoded size after deducting the transport envelope. MCP includes
/// a second copy of the result encoded as a JSON string.
#[derive(Clone, Copy)]
pub struct InboxBudget {
    pub bytes: usize,
    pub include_text_copy: bool,
}

// d and m are the delivery/message, t is the optional ticket. Both
// projections bind project, session, generation, direct, designation and grant.
pub use inbox_cursor::{InboxPageInput, InboxQuery};

const INBOX_RECIPIENT: &str = include_str!("reads/inbox_recipient.sql");

const DEFAULT_INBOX_BYTES: usize = 2 * 1024 * 1024;
const MAX_INBOX_ROWS: i64 = 10_000;

fn inbox_too_large() -> ReadError {
    ReadError::Rule("RESULT_TOO_LARGE", json!({}))
}

impl Default for InboxBudget {
    fn default() -> Self {
        Self {
            bytes: DEFAULT_INBOX_BYTES,
            include_text_copy: false,
        }
    }
}

impl InboxBudget {
    fn charge(&mut self, part: &str) -> Result<(), ReadError> {
        let mut cost = part.len();
        if self.include_text_copy {
            cost += part.len() + part.bytes().map(json_escape_overhead).sum::<usize>();
        }
        self.bytes = self.bytes.checked_sub(cost).ok_or_else(inbox_too_large)?;
        Ok(())
    }
}

fn json_escape_overhead(byte: u8) -> usize {
    match byte {
        b'"' | b'\\' | 8 | 9 | 10 | 12 | 13 => 1,
        0..=31 => 5,
        _ => 0,
    }
}

pub async fn inbox(
    db: &mut PgConnection,
    caller: &Subject,
    explicit_project: Option<&str>,
    eligible_projects: &[String],
    designated: bool,
    native_recovery: Vec<Value>,
) -> Result<Box<RawValue>, ReadError> {
    bounded_inbox(
        db,
        caller,
        InboxSelection {
            explicit_project,
            eligible_projects,
            designated,
            native_recovery,
            carry_deferred: false,
            page: None,
        },
        InboxBudget::default(),
    )
    .await
}

/// Runs in one snapshot, with one keyset page in flight and a bounded encoded result.
pub async fn bounded_inbox(
    db: &mut PgConnection,
    caller: &Subject,
    selection: InboxSelection<'_>,
    budget: InboxBudget,
) -> Result<Box<RawValue>, ReadError> {
    let InboxSelection {
        explicit_project,
        eligible_projects,
        designated,
        native_recovery,
        carry_deferred,
        page,
    } = selection;
    if caller.audience != Audience::Agent {
        return Err(Error::Unauthorized.into());
    }
    let designation = inbox_projects::designation(db, caller, designated).await?;
    let mut projects = inbox_projects::select(
        db,
        caller,
        explicit_project,
        eligible_projects,
        designated,
        designation,
    )
    .await?;
    projects.dedup();

    let scope = inbox_page::Scope::new(caller, &projects, eligible_projects, designation);
    if let Some(input) = page {
        return dispatch_page(
            db,
            &scope,
            explicit_project,
            input,
            (native_recovery, carry_deferred, budget),
        )
        .await;
    }
    let mut inbox = inbox_page::Inbox::new(budget, native_recovery, carry_deferred)?;
    inbox.scan(db, &scope).await?;
    inbox.finish()
}

async fn dispatch_page(
    db: &mut PgConnection,
    scope: &inbox_page::Scope<'_>,
    explicit_project: Option<&str>,
    input: InboxPageInput<'_>,
    (native_recovery, carry_deferred, budget): (Vec<Value>, bool, InboxBudget),
) -> Result<Box<RawValue>, ReadError> {
    if input.query.is_exact_pointer() {
        return pointer::read_exact(
            db,
            scope,
            explicit_project,
            pointer::PointerRequest {
                delivery_id: input.query.delivery_id,
                message_id: input.query.message_id,
                notification_ref: input.query.notification_ref,
                key: input.key,
            },
            (native_recovery, carry_deferred, budget),
        )
        .await;
    }
    if input.query.uses_actionable_view() {
        return actionable::read_actionable(
            db,
            scope,
            actionable::ActionableInput {
                query: &input.query,
                explicit_project,
                key: input.key,
                native_recovery,
                carry_deferred,
                budget,
            },
        )
        .await;
    }
    let mut inbox = inbox_page::Inbox::new(budget, native_recovery, carry_deferred)?;
    let page = inbox_cursor::Page::open(db, scope.caller, scope.projects, scope.designation, input)
        .await?;
    inbox.paginate(db, scope, page).await?;
    inbox.finish()
}

/// Read one Human Request under the caller's exact project grant.
/// Owners see the full owner record; agents see ticket-bound requests on non-trashed tickets.
pub async fn request_get(
    db: &mut PgConnection,
    caller: &Subject,
    project: &str,
    request: &str,
) -> Result<Value, ReadError> {
    match caller.audience {
        Audience::Owner => Ok(super::requests::view(db, project, request).await?),
        Audience::Agent => Ok(super::requests::agent_view(db, project, request).await?),
        _ => Err(Error::Unauthorized.into()),
    }
}

pub struct InboxSelection<'a> {
    pub explicit_project: Option<&'a str>,
    pub eligible_projects: &'a [String],
    pub designated: bool,
    pub native_recovery: Vec<Value>,
    pub carry_deferred: bool,
    pub page: Option<InboxPageInput<'a>>,
}
