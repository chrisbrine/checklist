//! A container folder is shared by the provider issuers in that Docker container.
//! Each issuer enrolls against its own ordinary workspace grant.

mod grant;
mod recognise;

use checklist_container_folder::{ContainerWorkspace, FolderAnswer, FolderBind, FolderState};
use checklist_domain::identity::{BrokerBinding, Installation};
use checklist_store_core::Error;
use checklist_store_identity::broker::{enrollment_target, machine_workspace};
use grant::{FolderGrant, GrantScope, attach, set_key};
use recognise::{Found, Observed};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// The authenticated issuer that asks.
#[derive(Clone, Copy)]
pub struct Caller<'a> {
    pub machine: &'a str,
    pub generation: i64,
    pub installation: Installation,
}

/// The binding that the conversation enrolled with.
#[derive(sqlx::FromRow)]
struct Pinned {
    id: String,
    folder: bool,
    open: bool,
}

/// Bind the folder, or say what the conversation's folder is bound to. The caller holds the
/// lock on container project grants.
pub async fn answer(
    db: &mut PgConnection,
    caller: Caller<'_>,
    request: &ContainerWorkspace,
) -> Result<Value, Error> {
    validate_fallback(&request.fallback)?;
    let workspace = machine_workspace(db, caller.machine, &request.fallback).await?;
    let observed = Observed::new(&request.folder)?;
    let found = Found::load(db, caller.machine, &request.peers, observed).await?;
    if let Some(bind) = &request.bind {
        return bind_folder(db, caller, request, bind, &found).await;
    }
    let scope = GrantScope {
        permission: workspace.permission,
        capabilities: workspace.capabilities,
    };
    let answer = resolve_folder(db, caller, request, &found, scope).await?;
    if request.folder.lasting.is_some() {
        return Ok(json!(answer));
    }
    // A host from before CL-1027 knows only a binding or nothing.
    Ok(answer
        .binding
        .map_or(Value::Null, |binding| json!({"binding":binding})))
}

async fn resolve_folder(
    db: &mut PgConnection,
    caller: Caller<'_>,
    request: &ContainerWorkspace,
    found: &Found<'_>,
    scope: GrantScope,
) -> Result<FolderAnswer, Error> {
    let pinned = pinned(db, caller.machine, &request.fallback).await?;
    let without = |state, conversation_stopped| {
        Ok(FolderAnswer {
            state,
            conversation_stopped,
            binding: None,
        })
    };
    let enrolled_here = pinned.as_ref().is_some_and(|pinned| pinned.folder);
    let project = match found.project() {
        Ok(project) => project,
        Err(state) => return without(state, enrolled_here),
    };
    let own: Vec<_> = found
        .usable(project)
        .filter(|row| row.machine_id == caller.machine)
        .collect();
    let ids: Vec<_> = own.iter().map(|row| row.id.as_str()).collect();
    set_key(db, found, &ids).await?;
    let row = match &pinned {
        Some(pinned) => match own.iter().find(|row| row.id == pinned.id) {
            None => return without(FolderState::BoundForNewConversations, enrolled_here),
            Some(_) if !pinned.open => return without(FolderState::ConversationEnded, true),
            Some(row) => (*row).clone(),
        },
        None => match own.first() {
            Some(row) => (*row).clone(),
            None => match follow_sibling(db, caller, request, found, (project, scope)).await? {
                Some(row) => row,
                None => return without(FolderState::ProjectClosed, false),
            },
        },
    };
    Ok(FolderAnswer {
        state: FolderState::Bound,
        conversation_stopped: false,
        binding: Some(row.binding(&request.fallback)?),
    })
}

/// Give the issuer its own binding, because a sibling issuer in its container proves one.
async fn follow_sibling(
    db: &mut PgConnection,
    caller: Caller<'_>,
    request: &ContainerWorkspace,
    found: &Found<'_>,
    (project, scope): (&str, GrantScope),
) -> Result<Option<FolderGrant>, Error> {
    let sibling = found.usable(project).next().ok_or(Error::Conflict)?;
    sibling.verify_peer(db, caller, request).await?;
    let target = (caller.machine, project);
    attach(db, target, &request.fallback, scope, found, Some(sibling)).await
}

/// The binding of the conversation's own session with this issuer, if it has one.
async fn pinned(
    db: &mut PgConnection,
    machine: &str,
    fallback: &BrokerBinding,
) -> Result<Option<Pinned>, Error> {
    let (_, session) = enrollment_target(db, machine, fallback).await?;
    let Some(session) = session else {
        return Ok(None);
    };
    let pinned = sqlx::query_as(include_str!("pinned.sql"))
        .bind(session)
        .fetch_one(db)
        .await?;
    Ok(Some(pinned))
}

fn validate_fallback(fallback: &BrokerBinding) -> Result<(), Error> {
    fallback.validate()?;
    let conversation = &fallback.conversation;
    if !fallback.is_container()
        || fallback.subagent.is_some()
        || !Uuid::parse_str(conversation)
            .is_ok_and(|id| !id.is_nil() && id.to_string() == *conversation)
    {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

async fn bind_folder(
    db: &mut PgConnection,
    caller: Caller<'_>,
    request: &ContainerWorkspace,
    bind: &FolderBind,
    found: &Found<'_>,
) -> Result<Value, Error> {
    let machine = caller.machine;
    let project = bind.project_id.to_string();
    verify_sibling(db, caller, request, found).await?;
    let scope = caller_scope(db, machine, &project, &request.fallback, bind).await?;
    if found.refuses_bind(&project) {
        return Err(Error::Conflict);
    }
    if configured_for_project(db, &project, request, bind).await? {
        return Ok(json!({
            "project_id": project,
            "configured": true,
            "bound": true,
            "binding_mode": "configured",
            "current_session_rebound": false,
            "next_step": "Folder matches an approved configured workspace for this project. Existing conversations keep their original enrollment; start a fresh conversation in this folder to enroll against it."
        }));
    }
    let target = (machine, project.as_str());
    let row = if let Some(row) = own_binding(found, target) {
        set_key(db, found, &[&row.id]).await?;
        row.clone()
    } else {
        let added = attach(db, target, &request.fallback, scope, found, None).await?;
        added.ok_or(Error::Unauthorized)?
    };
    Ok(bound_reply(&row, found.observed.key.is_some()))
}

fn own_binding<'a>(
    found: &'a Found<'_>,
    (machine, project): (&str, &str),
) -> Option<&'a FolderGrant> {
    let mut rows = found.usable(project);
    rows.find(|row| row.machine_id == machine)
}

/// A folder that only a sibling issuer has bound needs that issuer's signature here too.
async fn verify_sibling(
    db: &mut PgConnection,
    caller: Caller<'_>,
    request: &ContainerWorkspace,
    found: &Found<'_>,
) -> Result<(), Error> {
    let Ok(project) = found.project() else {
        return Ok(());
    };
    if own_binding(found, (caller.machine, project)).is_some() {
        return Ok(());
    }
    match found.usable(project).next() {
        Some(sibling) => sibling.verify_peer(db, caller, request).await,
        None => Ok(()),
    }
}

fn bound_reply(row: &FolderGrant, lasting: bool) -> Value {
    let time = if lasting {
        "The binding lasts when the agent container is recreated and when the host restarts."
    } else {
        "The binding ends with this container, because the file system gives no lasting identity: bind the folder again after the container was recreated."
    };
    json!({
        "project_id": row.project_id,
        "root_ref": row.root_ref,
        "configured": false,
        "bound": true,
        "binding_mode": "dynamic_folder",
        "lasting": lasting,
        "current_session_rebound": false,
        "next_step": format!("Folder is bound. {time} This conversation keeps its original enrollment; start a fresh conversation in this folder (Codex, Claude, or Gemini) to enroll with binding_source=\"folder\", file reservations, and work_source_capture.")
    })
}

async fn caller_scope(
    db: &mut PgConnection,
    machine: &str,
    project: &str,
    fallback: &BrokerBinding,
    bind: &FolderBind,
) -> Result<GrantScope, Error> {
    let id = bind.session_id.to_string();
    let binding = checklist_store_identity::broker::verify_broker_session(
        db,
        &id,
        bind.generation,
        Some(machine),
    )
    .await?;
    if binding.conversation != fallback.conversation
        || binding.native_installation != fallback.native_installation
        || binding.binding_scope != fallback.binding_scope
        || !binding.roles.contains("worker")
    {
        return Err(Error::Unauthorized);
    }
    sqlx::query_as(
        "SELECT a.permission, checklist.capability_intersection(
             checklist.capability_intersection(a.agent,a.workspace),a.machine) AS capabilities
         FROM checklist.broker_project_access($1,$2) a
         JOIN checklist.projects p ON p.id=a.project_id AND NOT p.archived
         JOIN checklist.project_grants g ON g.project_id=a.project_id
              AND g.issuer_id=a.session_id AND g.revoked_at IS NULL
         FOR SHARE OF p,g",
    )
    .bind(id)
    .bind(project)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)
}

async fn configured_for_project(
    db: &mut PgConnection,
    project: &str,
    request: &ContainerWorkspace,
    bind: &FolderBind,
) -> Result<bool, Error> {
    if bind.configured.len() > 2048 {
        return Err(Error::InvalidInput);
    }
    let configured: std::collections::BTreeMap<_, _> = bind.configured.iter().cloned().collect();
    let ids: Vec<_> = configured.keys().cloned().collect();
    let rows: Vec<(String, String, String, Vec<u8>)> = sqlx::query_as(
        "SELECT w.id::text,w.project_id::text,w.root_ref::text,w.root_fingerprint::bytea
         FROM checklist.workspace_grants w
         JOIN checklist.issuer_bindings m ON m.id=w.machine_id AND m.revoked_at IS NULL
         JOIN checklist.project_grants g ON g.issuer_id=m.id AND g.project_id=w.project_id
              AND (g.workspace_id IS NULL OR g.workspace_id=w.id) AND g.revoked_at IS NULL
         WHERE w.id=ANY($1) AND w.revoked_at IS NULL AND checklist.container_scope(w.binding_scope)",
    )
    .bind(&ids)
    .fetch_all(db)
    .await?;
    let mut matched = false;
    for (id, assigned, root, fingerprint) in rows {
        if request
            .folder
            .configured_fingerprint(&root, &configured[&id])?
            .as_bytes()
            != fingerprint
        {
            continue;
        }
        if assigned != project {
            return Err(Error::Conflict);
        }
        matched = true;
    }
    Ok(matched)
}

/// End every binding of the folder for this project: the rows of each issuer can have
/// different names, but they share the folder's key (CL-1027).
pub async fn revoke(db: &mut PgConnection, project: &str, root: &str) -> Result<u64, Error> {
    let ended = sqlx::query(
        "UPDATE checklist.workspace_grants SET revision=revision+1,revoked_at=clock_timestamp()
         WHERE project_id=$1 AND revoked_at IS NULL AND checklist.container_scope(binding_scope)
           AND (root_ref=$2 OR folder_key IN (
               SELECT folder_key FROM checklist.workspace_grants
               WHERE project_id=$1 AND root_ref=$2 AND folder_key IS NOT NULL))",
    )
    .bind(project)
    .bind(root)
    .execute(db)
    .await?;
    Ok(ended.rows_affected())
}
