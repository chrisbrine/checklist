//! Codex handoff records, scoped to the surrounding admitted transaction.
pub mod observation;
mod records;

use records::{
    Attempt, Record, Ticket, attempt_key, insert_record, latest_attempt, lock_ticket,
    preparation_key, select_attempt,
};
pub use records::{project_checkpoint, project_ticket};

use crate::desktop::{DesktopProvider, Target};
use checklist_domain::identity::{CODEX_HANDOFF_REPORT_CAPABILITY, identifier_valid};
use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

const ATTEMPT: &str = "codex_handoff_attempt";
const PREPARATION: &str = "codex_handoff_preparation";
const SESSION_LINK: &str = "task_session";
type Work = TransactionWork<CommandOutcome>;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Prepare {
    pub task_id: String,
    pub expected_revision: i64,
    pub provider: String,
    pub attempt_id: String,
}

#[derive(Clone, Copy)]
pub struct SessionBinding<'a> {
    pub session: &'a str,
    pub generation: i64,
}

pub async fn apply_worker(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    starts_thread: bool,
    binding: SessionBinding<'_>,
) -> Result<Work, Error> {
    let ticket = lock_ticket(db, project, task).await?;
    if !ticket.open {
        return Ok(failure("INVALID_TRANSITION"));
    }
    if starts_thread {
        start(db, project, task, &ticket, binding).await
    } else {
        attach(db, project, task, ticket.revision, binding).await
    }
}

pub async fn apply_prepare(
    db: &mut PgConnection,
    project: &str,
    input: Prepare,
    id: Uuid,
    principal: &str,
) -> Result<Work, Error> {
    let ticket = lock_ticket(db, project, &input.task_id).await?;
    if !ticket.open {
        return Ok(failure("INVALID_TRANSITION"));
    }
    if ticket.revision != input.expected_revision {
        return Ok(failure("REVISION_CONFLICT"));
    }
    let Some(attempt) = latest_attempt(db, project, &input.task_id).await? else {
        return Ok(failure("CODEX_HANDOFF_CHANGED"));
    };
    if !attempt.fallback()
        || attempt.details["attempt_id"] != input.attempt_id
        || !attempt.details["owner_send_receipt"].is_null()
    {
        return Ok(failure("CODEX_HANDOFF_CHANGED"));
    }
    let Some(basis) = attempt.details.get("workspace") else {
        return Ok(failure("CODEX_HANDOFF_WORKSPACE_UNAVAILABLE"));
    };
    let intended: Option<Workspace> =
        serde_json::from_value(basis.clone()).map_err(|_| Error::Conflict)?;
    let Some(workspace) = composer_workspace(db, project, intended.as_ref()).await? else {
        return Ok(failure("CODEX_HANDOFF_WORKSPACE_UNAVAILABLE"));
    };
    let data = json!({
        "project_id":project,"task_id":input.task_id,"revision":ticket.revision,
        "key":ticket.key,"provider":"codex","attempt_id":input.attempt_id,
        "started":false,"owner_send_required":true,"claim_acquired":false,
        "assignment_changed":false,
    });
    let mut details = data.clone();
    details["workspace"] = json!(workspace);
    insert_record(
        db,
        project,
        &input.task_id,
        Record {
            id: &preparation_key(id),
            family: PREPARATION,
            state: "prepared",
            actor: principal,
            details: &details,
        },
    )
    .await?;
    Ok(success(data))
}

async fn start(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    ticket: &Ticket,
    binding: SessionBinding<'_>,
) -> Result<Work, Error> {
    if latest_attempt(db, project, task)
        .await?
        .is_some_and(|attempt| attempt.state == "prepared")
    {
        return Ok(failure("CODEX_HANDOFF_PENDING"));
    }
    let session = binding.session;
    let (target, workspace) = desktop_starter(db, project, binding)
        .await?
        .map(|starter| {
            (
                starter.can_report.then_some(starter.target),
                Some(starter.workspace),
            )
        })
        .unwrap_or_default();
    let attempt = Uuid::new_v4();
    let mut response = start_data(project, task, &ticket.key, attempt);
    let state = prepare_response(project, task, attempt, target.is_some(), &mut response);
    let mut details = json!({"attempt_id":attempt,"target":target,"workspace":workspace});
    if state != "prepared" {
        details["outcome"] = response.clone();
    }
    insert_record(
        db,
        project,
        task,
        Record {
            id: &attempt_key(attempt),
            family: ATTEMPT,
            state,
            actor: session,
            details: &details,
        },
    )
    .await?;
    select_attempt(db, project, task, attempt).await?;
    let mut work = success(response);
    work.events.push(ticket_event(
        project,
        task,
        ticket.revision,
        session,
        if state == "prepared" {
            "codex_thread_prepared"
        } else {
            "codex_thread_requested"
        },
        json!({"attempt_id":attempt,"state":state}),
    ));
    Ok(work)
}

#[derive(Deserialize, Serialize, sqlx::FromRow)]
struct Workspace {
    id: String,
    revision: i64,
}

struct DesktopStarter {
    target: Target,
    workspace: Workspace,
    can_report: bool,
}

async fn desktop_starter(
    db: &mut PgConnection,
    project: &str,
    binding: SessionBinding<'_>,
) -> Result<Option<DesktopStarter>, Error> {
    // Admission already verified the current broker session and exact command scope.
    let native: Option<(String, String, String, i64, bool)> = sqlx::query_as(
        "SELECT s.native_installation::text,s.native_conversation_id::text,w.id::text,w.revision::bigint,
            checklist.capability_allows(g.capabilities, 'session_inbox', b.attestation->'roles' ? 'worker')
                AND checklist.capability_allows(g.capabilities, $4, false)
                AND checklist.capability_allows(a.capabilities, $4, false)
                AND checklist.capability_allows(b.attestation->'capabilities', $4, false)
                AND checklist.capability_allows(m.capabilities, $4, true)
         FROM checklist.sessions s
         JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
         JOIN checklist.session_projects p ON p.session_id=s.id AND p.project_id=$3
         JOIN checklist.project_grants g ON g.issuer_id=s.id AND g.project_id=p.project_id
         JOIN checklist.workspace_grants w ON w.id=b.workspace_id AND w.id=g.workspace_id
            AND w.id=p.workspace_id AND w.project_id=p.project_id AND w.machine_id=s.machine_id
         JOIN checklist.identity_workspace_capabilities a ON a.workspace_id=w.id
         JOIN checklist.project_grants m ON m.project_id=w.project_id AND m.issuer_id=w.machine_id
         WHERE s.id=$1 AND s.authorization_generation=$2 AND p.generation=$2
           AND s.provider='codex' AND s.native_subagent_id IS NULL AND s.parent_session_id IS NULL
           AND w.binding_scope='codex_desktop' AND b.attestation->>'binding_scope'='codex_desktop'
           AND w.revision=b.workspace_revision AND w.revoked_at IS NULL
           AND g.revoked_at IS NULL AND m.revoked_at IS NULL",
    )
    .bind(binding.session)
    .bind(binding.generation)
    .bind(project)
    .bind(CODEX_HANDOFF_REPORT_CAPABILITY)
    .fetch_optional(db)
    .await?;
    native
        .map(|(installation, conversation, id, revision, can_report)| {
            let conversation = conversation
                .parse::<Uuid>()
                .map_err(|_| Error::Unauthorized)?;
            if conversation.is_nil() {
                return Err(Error::Unauthorized);
            }
            Ok(DesktopStarter {
                target: Target {
                    project_id: project.into(),
                    session_id: binding.session.into(),
                    recipient_generation: binding.generation,
                    installation,
                    conversation,
                    provider: DesktopProvider::Codex,
                },
                workspace: Workspace { id, revision },
                can_report,
            })
        })
        .transpose()
}

async fn composer_workspace(
    db: &mut PgConnection,
    project: &str,
    intended: Option<&Workspace>,
) -> Result<Option<Workspace>, Error> {
    // A fallback from outside Desktop has no workspace of its own. Use the
    // sole approved Codex workspace, or refuse an ambiguous preparation.
    let mut candidates: Vec<Workspace> = sqlx::query_as(
        "SELECT w.id::text AS id,w.revision::bigint AS revision
         FROM checklist.workspace_grants w
         JOIN checklist.identity_workspace_capabilities a ON a.workspace_id=w.id
         JOIN checklist.identity_machines m ON m.issuer_id=w.machine_id
         JOIN checklist.issuer_bindings i ON i.id=m.issuer_id
         JOIN checklist.project_grants g ON g.project_id=w.project_id AND g.issuer_id=m.issuer_id
         WHERE w.project_id=$1 AND w.binding_scope='codex_desktop' AND w.revoked_at IS NULL
           AND i.kind='machine' AND i.revoked_at IS NULL AND m.providers ? 'codex'
           AND g.revoked_at IS NULL AND (g.workspace_id IS NULL OR g.workspace_id=w.id)
           AND checklist.capability_allows(a.capabilities, 'session_inbox', true)
           AND checklist.capability_allows(g.capabilities, 'session_inbox', true)
           AND ($2::text IS NULL OR (w.id=$2 AND w.revision=$3))
         ORDER BY w.id LIMIT 2 FOR SHARE OF i,g,m,w,a",
    )
    .bind(project)
    .bind(intended.map(|workspace| workspace.id.as_str()))
    .bind(intended.map(|workspace| workspace.revision))
    .fetch_all(db)
    .await?;
    Ok((candidates.len() == 1).then(|| candidates.remove(0)))
}

async fn attach(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    ticket_revision: i64,
    binding: SessionBinding<'_>,
) -> Result<Work, Error> {
    let session = binding.session;
    let generation = binding.generation.to_string();
    let existing: Option<(String, i64)> = sqlx::query_as(
        "SELECT id::text,revision::bigint FROM checklist.workflow_records
         WHERE project_id=$1 AND task_id=$2 AND family='task_session' AND parent_id=$3
           AND state='linked' AND details->>'session_authorization_generation'=$4
         ORDER BY created_at,id LIMIT 1",
    )
    .bind(project)
    .bind(task)
    .bind(session)
    .bind(&generation)
    .fetch_optional(&mut *db)
    .await?;
    let insert = existing.is_none();
    let (id, revision) = existing.unwrap_or_else(|| (Uuid::new_v4().to_string(), 1));
    let data = json!({
        "id":id,"project_id":project,"task_id":task,"session_id":session,
        "session_authorization_generation":generation,"purpose":"context","state":"linked",
        "binding_current":true,"current_state":"linked","revision":revision,
        "claim_acquired":false,"assignment_changed":false,
    });
    let mut work = success(data);
    if insert {
        sqlx::query(
            "INSERT INTO checklist.workflow_records
             (id,project_id,task_id,family,revision,parent_id,state,actor,created_at,details)
             VALUES ($1,$2,$3,$4,1,$5,'linked',$5,clock_timestamp(),$6)",
        )
        .bind(&id)
        .bind(project)
        .bind(task)
        .bind(SESSION_LINK)
        .bind(session)
        .bind(json!({"purpose":"context","session_authorization_generation":generation}))
        .execute(db)
        .await?;
        work.events.push(ticket_event(
            project,
            task,
            ticket_revision,
            session,
            "session_context_attached",
            json!({"task_session_id":id,"session_id":session,"purpose":"context"}),
        ));
    }
    Ok(work)
}

pub fn check_scope(project: &str, task: &str) -> Result<(), Error> {
    if !identifier_valid(project) || !identifier_valid(task) {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

fn start_data(project: &str, task: &str, key: &str, attempt: Uuid) -> Value {
    json!({
        "project_id":project,"task_id":task,"key":key,"provider":"codex","attempt_id":attempt,
        "host_route":"codex_app.create_thread","started":false,"claim_acquired":false,"assignment_changed":false,
    })
}

fn set_fallback(data: &mut Value, state: &str) {
    data["state"] = json!(state);
    data["fallback"] = json!({"kind":"composer_owner_send","owner_send_required":true});
}

fn success(data: Value) -> Work {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(data),
    )))
}

fn failure(code: &str) -> Work {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Failure {
        code: code.into(),
        body: None,
    }))
}

fn ticket_event(
    project: &str,
    task: &str,
    revision: i64,
    actor: &str,
    kind: &str,
    payload: Value,
) -> EventDraft {
    EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(project.into()),
        entity_id: Some(task.into()),
        actor: actor.into(),
        kind: kind.into(),
        entity_kind: Some("task".into()),
        entity_revision: Some(revision),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload,
    }
}

fn prepare_response(
    project: &str,
    task: &str,
    attempt: Uuid,
    available: bool,
    response: &mut Value,
) -> &'static str {
    if available {
        let selectors = json!({"project_id":project,"task_id":task});
        let prompt = format!(
            "Use Checklist for this ticket. Read the exact ticket and its project rules. \
             Attach this verified conversation using the Checklist MCP tool session_attach_task \
             with these selectors: {selectors}. Attachment leaves the claim and assignment \
             unchanged. Checklist native start reference: {attempt}"
        );
        response["state"] = json!("prepared");
        response["host_request"] = json!({"tool":"codex_app.create_thread","prompt":prompt});
        "prepared"
    } else {
        set_fallback(response, "unavailable");
        "unavailable"
    }
}
