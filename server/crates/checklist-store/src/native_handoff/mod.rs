//! Codex handoff receipts and worker-owned context attachment.

mod observation;

pub use observation::{Observation, StartOutcome};

use crate::{
    Error,
    admission::{CommandOutcome, Receipt, ReceiptBody, RemovalScope, Terminal, TransactionWork},
    desktop_observations::{DesktopProvider, Target},
    events::EventDraft,
    identity::{
        AgentAction, AgentCommand, AuthError, IdentityService, Mutation, OwnerCommand, Subject,
    },
};
use checklist_domain::{
    identity::{Audience, Digest, Permission, identifier_valid},
    tickets::closing,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub const START: &str = "codex_thread_start";
pub const ATTACH: &str = "session_attach_task";
pub const PREPARE: &str = "task_handoff_prepare";
pub const WORKER_COMMANDS: &[&str] = &[START, ATTACH];
const ATTEMPT: &str = "codex_handoff_attempt";
const PREPARATION: &str = "codex_handoff_preparation";
const REPORT_CAPABILITY: &str = "codex_handoff_report";
const SESSION_LINK: &str = "task_session";
type Work = TransactionWork<CommandOutcome>;

pub fn agent_action(method: &str) -> Option<AgentAction> {
    let method = WORKER_COMMANDS
        .iter()
        .copied()
        .find(|name| *name == method)?;
    Some(AgentAction {
        method,
        capability: method,
        role: "worker",
        permission: Permission::Write,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Task {
    task_id: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Prepare {
    task_id: String,
    expected_revision: i64,
    provider: String,
    attempt_id: String,
}

impl IdentityService {
    pub async fn native_handoff_worker(
        &self,
        access: &str,
        project: &str,
        method: &str,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, AuthError> {
        let action = agent_action(method).ok_or(Error::InvalidInput)?;
        let input: Task = serde_json::from_value(args.clone()).map_err(|_| Error::InvalidInput)?;
        check_scope(project, &input.task_id)?;
        if mutation.signature.is_some() {
            return Err(Error::InvalidInput.into());
        }
        let subject = self.authenticate(access, Audience::Agent).await?;
        Ok(self
            .submit_agent_boxed(
                access,
                AgentCommand {
                    project,
                    action,
                    mutation,
                    args,
                },
                (project.to_owned(), input.task_id, subject),
                move |db, (project, task, subject)| {
                    Box::pin(async move {
                        let ticket = lock_ticket(db, project, task).await?;
                        if !ticket.open {
                            return Ok(failure("INVALID_TRANSITION"));
                        }
                        if action.method == START {
                            start(db, project, task, &ticket, subject).await
                        } else {
                            attach(db, project, task, ticket.revision, subject).await
                        }
                    })
                },
            )
            .await?)
    }

    pub async fn native_handoff_prepare(
        &self,
        access: &str,
        project: &str,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, AuthError> {
        let input: Prepare =
            serde_json::from_value(args.clone()).map_err(|_| Error::InvalidInput)?;
        check_scope(project, &input.task_id)?;
        if input.provider != "codex"
            || input.expected_revision < 1
            || !identifier_valid(&input.attempt_id)
        {
            return Err(Error::InvalidInput.into());
        }
        let id = mutation
            .command_id
            .parse::<crate::admission::CommandId>()?
            .as_uuid();
        let command = OwnerCommand {
            method: PREPARE,
            project: Some(project),
            command_id: mutation.command_id,
            admission: mutation.admission,
            signature: mutation.signature,
            args,
            legacy_digest: None,
            removal_scope: RemovalScope::Project,
            removes_content: false,
        };
        let project_id = project.to_owned();
        self.submit_owner_with_work_fence(access, command, true, move |db, owner| {
            let input = input.clone();
            let project = project_id.clone();
            Box::pin(async move {
                let ticket = lock_ticket(db, &project, &input.task_id).await?;
                if !ticket.open {
                    return Ok(failure("INVALID_TRANSITION"));
                }
                if ticket.revision != input.expected_revision {
                    return Ok(failure("REVISION_CONFLICT"));
                }
                let Some(attempt) = latest_attempt(db, &project, &input.task_id).await? else {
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
                let Some(workspace) = composer_workspace(db, &project, intended.as_ref()).await?
                else {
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
                    &project,
                    &input.task_id,
                    Record {
                        id: &preparation_key(id),
                        family: PREPARATION,
                        state: "prepared",
                        actor: owner.principal(),
                        details: &details,
                    },
                )
                .await?;
                Ok(success(data))
            })
        })
        .await
    }
}

async fn start(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    ticket: &Ticket,
    subject: &Subject,
) -> Result<Work, Error> {
    if latest_attempt(db, project, task)
        .await?
        .is_some_and(|attempt| attempt.state == "prepared")
    {
        return Ok(failure("CODEX_HANDOFF_PENDING"));
    }
    let session = subject.issuer_id();
    let (target, workspace) = desktop_starter(db, project, subject)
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
    let state = if target.is_some() {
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
        set_fallback(&mut response, "unavailable");
        "unavailable"
    };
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
    subject: &Subject,
) -> Result<Option<DesktopStarter>, Error> {
    // Admission already verified the current broker session and exact command scope.
    let native: Option<(String, String, String, i64, bool)> = sqlx::query_as(
        "SELECT s.native_installation::text,s.native_conversation_id::text,w.id::text,w.revision::bigint,
            g.capabilities ? 'session_inbox' AND g.capabilities ? $4
                AND a.capabilities ? $4 AND m.capabilities ? $4
                AND b.attestation->'capabilities' ? $4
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
    .bind(subject.issuer_id())
    .bind(subject.generation())
    .bind(project)
    .bind(REPORT_CAPABILITY)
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
                    session_id: subject.issuer_id().into(),
                    recipient_generation: subject.generation(),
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
           AND a.capabilities ? 'session_inbox' AND g.capabilities ? 'session_inbox'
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
    subject: &Subject,
) -> Result<Work, Error> {
    let session = subject.issuer_id();
    let generation = subject.generation().to_string();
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

/// Add the fallback to an already authorized exact ticket projection in the same
/// snapshot, after the decoded base record has been read from the cache.
pub async fn project_ticket(
    db: &mut PgConnection,
    project: &str,
    ticket: &mut Value,
) -> Result<(), Error> {
    ticket
        .as_object_mut()
        .ok_or(Error::Conflict)?
        .remove("codex_handoff");
    if ["archived", "trashed", "purged"]
        .iter()
        .any(|flag| ticket[*flag] == true)
        || ticket["status_category"].as_str().is_none_or(closing)
    {
        return Ok(());
    }
    let task = ticket["id"].as_str().ok_or(Error::Conflict)?;
    if let Some(attempt) = latest_attempt(db, project, task)
        .await?
        .filter(Attempt::fallback)
    {
        ticket["codex_handoff"] = json!({
            "state":attempt.state,"attempt_id":attempt.details["attempt_id"],
            "owner_send_receipt":attempt.details["owner_send_receipt"],
        });
    }
    Ok(())
}

struct Ticket {
    key: String,
    revision: i64,
    open: bool,
}

async fn lock_ticket(db: &mut PgConnection, project: &str, task: &str) -> Result<Ticket, Error> {
    let (key, revision, visible, category): (String, i64, bool, Option<String>) = sqlx::query_as(
        "SELECT t.key::text,t.revision::bigint,
             NOT (p.archived OR t.archived OR t.trashed),s.category
         FROM checklist.tickets t JOIN checklist.projects p ON p.id=t.project_id
         LEFT JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
         WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged FOR SHARE OF p,t",
    )
    .bind(project)
    .bind(task)
    .fetch_optional(db)
    .await?
    .ok_or(Error::NotFound)?;
    Ok(Ticket {
        key,
        revision,
        open: visible
            && category
                .as_deref()
                .is_some_and(|category| !closing(category)),
    })
}

struct Attempt {
    state: String,
    details: Value,
}

impl Attempt {
    fn fallback(&self) -> bool {
        matches!(self.state.as_str(), "unavailable" | "refused" | "failed")
    }
}

async fn latest_attempt(
    db: &mut PgConnection,
    project: &str,
    task: &str,
) -> Result<Option<Attempt>, Error> {
    let row: Option<(String, Value)> = sqlx::query_as(
        "SELECT a.state,a.details::jsonb FROM checklist.workflow_records c
         JOIN checklist.workflow_records a ON a.id=c.parent_id
            AND a.project_id=c.project_id AND a.task_id=c.task_id AND a.family=$4
         JOIN checklist.projects p ON p.id=c.project_id AND NOT p.archived
         WHERE c.project_id=$1 AND c.task_id=$2 AND c.id=$3 AND c.family='codex_handoff_current'",
    )
    .bind(project)
    .bind(task)
    .bind(current_key(project, task)?)
    .bind(ATTEMPT)
    .fetch_optional(db)
    .await?;
    Ok(row.map(|(state, details)| Attempt { state, details }))
}

async fn select_attempt(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    id: Uuid,
) -> Result<(), Error> {
    // Use the selected row under the project fence even if wall time moves backward.
    let updated = sqlx::query(
        "INSERT INTO checklist.workflow_records AS c
         (id,project_id,task_id,family,revision,parent_id,state,created_at,details)
         VALUES ($1,$2,$3,'codex_handoff_current',1,$4,'current',clock_timestamp(),'{}')
         ON CONFLICT(id) DO UPDATE SET parent_id=excluded.parent_id,revision=c.revision+1
         WHERE c.project_id=excluded.project_id AND c.task_id=excluded.task_id AND c.family=excluded.family",
    )
    .bind(current_key(project, task)?)
    .bind(project)
    .bind(task)
    .bind(attempt_key(id))
    .execute(db)
    .await?;
    if updated.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn current_key(project: &str, task: &str) -> Result<String, Error> {
    let digest = Digest::canonical(&(project, task))?;
    Ok(format!("codex-handoff-current:{digest}"))
}

struct Record<'a> {
    id: &'a str,
    family: &'a str,
    state: &'a str,
    actor: &'a str,
    details: &'a Value,
}

async fn insert_record(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    record: Record<'_>,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO checklist.workflow_records
         (id,project_id,task_id,family,revision,state,actor,created_at,details)
         VALUES ($1,$2,$3,$4,1,$5,$6,clock_timestamp(),$7)",
    )
    .bind(record.id)
    .bind(project)
    .bind(task)
    .bind(record.family)
    .bind(record.state)
    .bind(record.actor)
    .bind(record.details)
    .execute(db)
    .await?;
    Ok(())
}

fn attempt_key(id: Uuid) -> String {
    format!("codex-handoff-attempt:{id}")
}

fn preparation_key(id: Uuid) -> String {
    format!("codex-handoff-preparation:{id}")
}

fn check_scope(project: &str, task: &str) -> Result<(), Error> {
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
