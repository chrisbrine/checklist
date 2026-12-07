//! Transactional project records and the shared work fence.

pub use checklist_store_projects::epics;
mod attachments;
pub mod cache;
pub mod taxonomy;
pub mod ticket_page;

use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork};
use checklist_store_core::Error;
use checklist_store_events::EventDraft;
use ticket_effects as tickets;
mod records;
use checklist_store_projects::compatibility_policy::retire_icon_reference;
pub use records::create;
pub use records::{ProjectIcon, icon_upload};
use records::{edit, save_icon, save_settings, validate_settings};
mod context_notice;
pub use context_notice::ContextNotice;
mod hooks;
pub use hooks::{Context, Effects, HookFuture, PolicyChange, ProjectHooks, Projection};
pub(crate) mod ticket_effects;
use checklist_domain::{
    identity::Origin,
    projects::{DEFAULT_STATUSES, key_prefix},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub use checklist_store_projects::{
    CommandResult, Fault, effective_policy, id, new_id, project, revision, string,
};
pub use checklist_store_projects::{Read, ReadError, ResourceView};

pub use checklist_store_projects::{Actor, ReadState};

pub async fn project_list(
    db: &mut PgConnection,
    state: &ReadState<'_>,
) -> Result<Vec<Value>, Error> {
    let mut rows = checklist_store_projects::project_list(db, state.grants).await?;
    if state.owner {
        checklist_store_projects::workspace::add_labels(db, &mut rows).await?;
    }
    Ok(rows)
}

pub async fn read(
    db: &mut PgConnection,
    read: Read<'_>,
    args: &Value,
    state: &ReadState<'_>,
) -> CommandResult {
    match read {
        Read::Projects => {
            let mut rows = project_list(db, state).await?;
            if args["include_archived"] != true {
                rows.retain(|row| row["archived"] != true);
            }
            Ok(json!({"projects":rows}))
        }
        Read::Resolve => {
            // The caller's verified broker grants, never a supplied server path.
            if state.owner
                || args.get("root_path").is_some()
                || args.get("workspace_path").is_some()
            {
                return Err(Error::InvalidInput.into());
            }
            let rows = project_list(db, state).await?;
            let status = match rows.len() {
                0 => "unregistered",
                1 => "registered",
                _ => "ambiguous",
            };
            Ok(json!({"state":status,"projects":rows}))
        }
        Read::Taxonomy(p) => Ok(taxonomy::read_version(db, p, args["revision"].as_i64()).await?),
        Read::Policy(p) => read_policy(db, p, args).await,
        Read::Epics(p) => epics::list(db, p, args, state).await,
        Read::Tickets(_) | Read::Triages(_) => unreachable!("route supplies a content validator"),
        Read::Ticket(p, t) => Ok(tickets::get(db, p, t).await?),
        Read::Attachments(p, t) => attachments::page(db, p, t, args, state).await,
        Read::Relations(p, t) => Ok(tickets::relation_list(db, p, t).await?),
    }
}

pub fn operation_method(method: &str) -> Option<&'static str> {
    match method {
        "status_retire" => Some("status_retire"),
        "relation_import" => Some("relation_import"),
        "epic_delete" => Some("epic_delete"),
        "media_type_adopt" => Some("media_type_adopt"),
        "media_type_retire" => Some("media_type_retire"),
        "project_settings_save" => Some("project_settings_save"),
        "project_icon_import" => Some("project_icon_import"),
        _ => None,
    }
}

pub fn guards_project_settings(method: &str) -> bool {
    matches!(method, "project_settings_save" | "project_icon_import")
}

pub async fn write(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    context: Context<'_>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    write_with_origin(db, method, pid, args, context).await
}

pub async fn write_with_origin(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    context: Context<'_>,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    if requires_operation(method, args) {
        if guards_project_settings(method) {
            let result = match guarded_project(db, pid, method, context.actor).await {
                Ok(current) => validate_guarded_arguments(method, &current, args),
                Err(fault) => Err(fault),
            };
            if let Err(fault) = result {
                return Ok(TransactionWork::new(CommandOutcome::Complete(failure(
                    fault,
                )?)));
            }
        }
        let data = json!({"args":args,"owner_proof_id":context.actor.proof});
        let fits: bool = sqlx::query_scalar("SELECT octet_length($1::jsonb::text) <= 262144")
            .bind(&data)
            .fetch_one(db)
            .await?;
        if !fits {
            return Ok(TransactionWork::new(CommandOutcome::Complete(
                Terminal::Failure {
                    code: "RESULT_TOO_LARGE".into(),
                    body: None,
                },
            )));
        }
        return Ok(TransactionWork::new(CommandOutcome::Queue {
            intent: ReceiptBody::Inline(data),
        }));
    }
    let work = execute_with_origin(db, method, pid, args, context).await?;
    Ok(TransactionWork {
        outcome: CommandOutcome::Complete(work.outcome),
        events: work.events,
        wake_jobs: work.wake_jobs,
        protected_refcount: work.protected_refcount,
    })
}

fn validate_guarded_arguments(method: &str, current: &Value, args: &Value) -> Result<(), Fault> {
    if method == "project_icon_import" {
        icon_upload(args)?;
        return revision(args, current["revision"].as_i64().ok_or(Error::Conflict)?);
    }
    validate_settings(current, args)
}

pub async fn finish_icon(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    actor: &Actor,
    icon: ProjectIcon<'_>,
) -> Result<TransactionWork<Terminal>, Error> {
    let result = async {
        let current = guarded_project(db, Some(project), "project_icon_import", actor).await?;
        validate_guarded_arguments("project_icon_import", &current, args)?;
        save_icon(db, project, &current, icon, actor).await
    }
    .await;
    match result {
        Ok(work) => Ok(work),
        Err(fault) => Ok(TransactionWork::new(failure(fault)?)),
    }
}

fn failure(fault: Fault) -> Result<Terminal, Error> {
    match fault {
        Fault::Rule(code, details) => Ok(Terminal::Failure {
            code: code.into(),
            body: Some(ReceiptBody::Inline(details)),
        }),
        Fault::Store(error) => Err(error),
    }
}

fn requires_operation(method: &str, args: &Value) -> bool {
    if method == "project_settings_save" {
        return ["brief", "pinned_decisions", "policy", "policy_proposal_id"]
            .into_iter()
            .any(|field| args.get(field).is_some());
    }
    operation_method(method).is_some()
}

pub async fn execute(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    context: Context<'_>,
) -> Result<TransactionWork<Terminal>, Error> {
    execute_with_origin(db, method, pid, args, context).await
}

async fn execute_with_origin(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    context: Context<'_>,
) -> Result<TransactionWork<Terminal>, Error> {
    let mut events = Vec::new();
    let mut effects = Effects {
        actor: context.actor,
        events: &mut events,
        origin: context.origin,
        hooks: context.hooks,
    };
    let result = apply_with_origin(db, method, pid, args, &mut effects).await;
    match result {
        Ok(value) => {
            let body = receipt_payload(db, value).await?;
            let mut work = TransactionWork::new(Terminal::Success(body));
            work.events = events;
            Ok(work)
        }
        Err(Fault::Store(error))
            if method == "epic_delete" && matches!(error.sqlstate(), Some("55P03" | "57014")) =>
        {
            Ok(TransactionWork::new(Terminal::Failure {
                code: "EPIC_HISTORY_UNPROVEN".into(),
                body: Some(ReceiptBody::Inline(json!({}))),
            }))
        }
        Err(fault) => Ok(TransactionWork::new(failure(fault)?)),
    }
}

pub async fn apply(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    effects: &mut Effects<'_>,
) -> CommandResult {
    apply_with_origin(db, method, pid, args, effects).await
}

async fn apply_with_origin(
    db: &mut PgConnection,
    method: &str,
    pid: Option<&str>,
    args: &Value,
    effects: &mut Effects<'_>,
) -> CommandResult {
    if method == "project_settings_save" {
        let current = guarded_project(db, pid, method, effects.actor).await?;
        return save_settings(db, pid.ok_or(Error::InvalidInput)?, &current, args, effects).await;
    }
    let indexed = reference_fence(db, method).await?;
    if method == "project_create" {
        if effects.actor.proof.is_none() || pid.is_some() {
            return Err(Fault::code("FORBIDDEN"));
        }
        return create(db, args, effects).await;
    }
    let pid = pid.ok_or_else(|| Fault::code("INVALID_INPUT"))?;
    let current = guarded_project(db, Some(pid), method, effects.actor).await?;
    if let Some(validator) = args["if_match"].as_str() {
        require_current_tag(db, pid, method, args, validator, effects).await?;
    }
    match method {
        "project_edit" | "project_archive" => edit(db, pid, current, args, method, effects).await,
        "status_create" | "status_edit" | "status_retire" | "tag_create" | "tag_edit"
        | "tag_retire" => {
            taxonomy::write(db, pid, method, args, effects.actor, effects.events).await
        }
        "epic_create" | "epic_edit" | "group_membership" => {
            epics::write(db, pid, method, args, effects.actor, effects.events).await
        }
        "epic_delete" if !indexed => Err(Fault::code("EPIC_HISTORY_UNPROVEN")),
        "epic_delete" => epics::delete(db, pid, args, effects.actor, effects.events).await,
        _ => tickets::write(db, pid, method, args, effects.actor, effects.events).await,
    }
}

async fn guarded_project(
    db: &mut PgConnection,
    pid: Option<&str>,
    method: &str,
    actor: &Actor,
) -> CommandResult {
    let pid = pid.ok_or(Error::InvalidInput)?;
    lock_project_work(db, pid).await?;
    let current = project(db, pid).await?;
    if current["archived"] == true && method != "project_archive" {
        return Err(Fault::code("PROJECT_ARCHIVED"));
    }
    require_rule_change(method, &current, actor)?;
    Ok(current)
}

pub use checklist_store_core::lock_project_work;

const PART_BYTES: usize = 256 * 1024;

async fn receipt_payload(db: &mut PgConnection, value: Value) -> Result<ReceiptBody, Error> {
    let bytes = serde_json::to_vec(&value).map_err(|_| Error::InvalidInput)?;
    if bytes.len() < PART_BYTES / 2 {
        return Ok(ReceiptBody::Inline(value));
    }
    Ok(ReceiptBody::Payload(
        checklist_store_admission::save_payload(db, &bytes).await?,
    ))
}

pub use checklist_store_admission::{read_raw_receipt_payload, read_receipt_payload};
pub use checklist_store_projects::resource_etag;

pub async fn project_ticket(
    db: &mut PgConnection,
    project: &str,
    ticket: &mut Value,
    projection: Projection<'_>,
    hooks: &dyn ProjectHooks,
) -> Result<(), Fault> {
    hooks.project_ticket(db, project, ticket, projection).await
}

async fn require_current_tag(
    db: &mut PgConnection,
    project: &str,
    method: &str,
    args: &Value,
    validator: &str,
    effects: &Effects<'_>,
) -> Result<(), Fault> {
    if !matches!(
        method,
        "task_edit" | "task_transition" | "task_archive" | "task_link"
    ) {
        return Err(Fault::code("INVALID_INPUT"));
    }
    let reference = if let Some(task) = args.get("task_id") {
        id(task)?
    } else {
        string(&args["key"], 4000, false)?
    };
    let mut task = tickets::get(db, project, reference).await?;
    project_ticket(
        db,
        project,
        &mut task,
        Projection {
            owner: effects.actor.proof.is_some(),
            origin: effects.origin,
        },
        effects.hooks,
    )
    .await?;
    let (incarnation, epoch, generation): (Uuid, i64, i64) = sqlx::query_as(
        "SELECT i.incarnation,i.authority_epoch::bigint,g.generation::bigint
        FROM checklist.installation i JOIN checklist.project_grants g ON g.project_id=$1
        WHERE i.singleton AND g.issuer_id=$2 AND g.revoked_at IS NULL",
    )
    .bind(project)
    .bind(&effects.actor.issuer)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)?;
    let audience = if effects.actor.proof.is_some() {
        "owner"
    } else {
        "agent"
    };
    let bind = json!([
        incarnation,
        epoch,
        audience,
        effects.actor.issuer,
        effects.actor.generation,
        effects.actor.key_version,
        [[project, generation]]
    ]);
    let etag = resource_etag(&bind, "task_get", Some(project), &json!({}), &task, None)?;
    if validator != etag {
        return Err(Fault::Rule(
            "REVISION_CONFLICT",
            json!({"current_revision":task["revision"]}),
        ));
    }
    Ok(())
}

async fn read_policy(db: &mut PgConnection, p: &str, args: &Value) -> CommandResult {
    let project = project(db, p).await?;
    let current = project["policy_revision"].as_i64().ok_or(Error::Conflict)?;
    let version = args["revision"].as_i64().unwrap_or(current);
    let policy = if args.get("revision").is_none() {
        let kind = if let Some(task) = args.get("task_id") {
            let task = tickets::raw(db, p, id(task)?).await?;
            task["kind"].as_str().unwrap_or("work").to_owned()
        } else {
            String::new()
        };
        effective_policy(&project["policy"], &kind)
    } else if version == current {
        project["policy"].clone()
    } else {
        sqlx::query_scalar(
            "SELECT details->'policy' FROM checklist.project_revisions
                    WHERE project_id=$1 AND family='policy_revision' AND version=$2",
        )
        .bind(p)
        .bind(version)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?
    };
    Ok(json!({"policy":policy,"revision":version}))
}

fn require_rule_change(method: &str, current: &Value, actor: &Actor) -> Result<(), Fault> {
    let gated = method.starts_with("project_")
        || method.starts_with("status_")
        || method.starts_with("tag_")
        || matches!(method, "epic_delete" | "relation_import" | "task_archive");
    if gated && actor.proof.is_none() && current["policy"]["agent_rule_changes"] == "owner_only" {
        return Err(Fault::code("HUMAN_CHANNEL_REQUIRED"));
    }
    Ok(())
}

async fn reference_fence(db: &mut PgConnection, method: &str) -> Result<bool, Fault> {
    let reference_lock = if matches!(method, "epic_delete" | "relation_import") {
        "SELECT index_ready FROM checklist.epic_reference_fence WHERE singleton FOR UPDATE"
    } else {
        "SELECT index_ready FROM checklist.epic_reference_fence WHERE singleton FOR SHARE"
    };
    if method == "epic_delete" {
        sqlx::query("SET LOCAL lock_timeout='250ms'")
            .execute(&mut *db)
            .await?;
    }
    let indexed: bool = sqlx::query_scalar(reference_lock)
        .fetch_one(&mut *db)
        .await?;
    Ok(indexed)
}
