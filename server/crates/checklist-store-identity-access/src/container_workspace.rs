//! A container folder is shared by the provider issuers in that Docker container.
//! Each issuer enrolls against its own ordinary workspace grant.

mod grant;

use super::{AuthError, IdentityService};
use checklist_domain::identity::{
    Audience, BrokerBinding, ContainerWorkspace, Digest, FolderBind, Installation,
    RouteConflictReport,
};
use checklist_store_communication_service::communication::admit_route_conflict;
use checklist_store_core::{Error, Lane};
use checklist_store_identity::broker::{
    enrollment_target, lock_container_project_grants, machine_workspace,
};
use grant::{FolderGrant, GrantScope, attach, find};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

impl IdentityService {
    pub async fn container_workspace(
        &self,
        access: &str,
        request: ContainerWorkspace,
    ) -> Result<Value, AuthError> {
        let root = request.folder.root_ref().map_err(Error::from)?;
        let (mut db, state) = self.primary.begin(Lane::Write).await?;
        lock_container_project_grants(&mut db).await?;
        let machine = self
            .check_access(&mut db, access, Audience::Machine, state.authority_epoch)
            .await?;
        let identity = self.primary.identity();
        let installation = Installation {
            server_id: identity.server_id,
            incarnation: identity.incarnation,
        };
        let caller = (machine.issuer_id(), machine.generation());
        let result = select(&mut db, caller, installation, &root, request).await?;
        db.commit().await?;
        Ok(result)
    }

    pub async fn record_route_conflict(
        &self,
        access: &str,
        report: RouteConflictReport,
    ) -> Result<Value, AuthError> {
        admit_route_conflict(&self.primary, &self.credentials, access, &report).await
    }
}

async fn select(
    db: &mut PgConnection,
    caller: (&str, i64),
    installation: Installation,
    root: &str,
    request: ContainerWorkspace,
) -> Result<Value, Error> {
    let machine = caller.0;
    let fallback = &request.fallback;
    validate_fallback(fallback)?;
    let workspace = machine_workspace(db, machine, fallback).await?;
    let fingerprint = request.folder.fingerprint(root)?;
    let folder = find(db, machine, root).await?;
    let usable = folder
        .as_ref()
        .filter(|grant| grant.usable(fingerprint.as_bytes()));
    if let Some(grant) = usable {
        grant
            .verify_peer(db, caller, installation, &request)
            .await?;
    }
    if let Some(bind) = &request.bind {
        return bind_folder(db, (machine, root), &request, bind, folder.as_ref()).await;
    }
    let Some(folder) = usable else {
        return Ok(Value::Null);
    };
    let scope = GrantScope {
        permission: workspace.permission,
        capabilities: workspace.capabilities,
    };
    resolve_folder(db, (machine, root), request, folder, scope, fingerprint).await
}

async fn resolve_folder(
    db: &mut PgConnection,
    (machine, root): (&str, &str),
    request: ContainerWorkspace,
    folder: &FolderGrant,
    scope: GrantScope,
    fingerprint: Digest,
) -> Result<Value, Error> {
    if !can_enroll(db, machine, &request.fallback, folder.own_id(machine)).await? {
        return Ok(Value::Null);
    }
    let Some(id) = attach(
        db,
        (machine, &folder.project_id, root),
        &request,
        scope,
        Some(folder),
        true,
    )
    .await?
    else {
        return Ok(Value::Null);
    };
    let mut binding = request.fallback;
    binding.workspace_id = id;
    binding.root_ref = root.to_owned();
    binding.root_fingerprint = fingerprint;
    Ok(json!({"binding":binding}))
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

async fn can_enroll(
    db: &mut PgConnection,
    machine: &str,
    fallback: &BrokerBinding,
    own_id: Option<&str>,
) -> Result<bool, Error> {
    let (_, session) = enrollment_target(db, machine, fallback).await?;
    let Some(session) = session else {
        return Ok(true);
    };
    let pinned: String = sqlx::query_scalar(
        "SELECT workspace_id::text FROM checklist.identity_broker_sessions WHERE session_id=$1",
    )
    .bind(session)
    .fetch_one(db)
    .await?;
    Ok(own_id == Some(&pinned))
}

async fn bind_folder(
    db: &mut PgConnection,
    (machine, root): (&str, &str),
    request: &ContainerWorkspace,
    bind: &FolderBind,
    folder: Option<&FolderGrant>,
) -> Result<Value, Error> {
    let project = bind.project_id.to_string();
    let scope = caller_scope(db, machine, &project, &request.fallback, bind).await?;
    let fingerprint = request.folder.fingerprint(root)?;
    check_existing(folder, &project, fingerprint.as_bytes())?;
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
    attach(db, (machine, &project, root), request, scope, folder, false)
        .await?
        .ok_or(Error::Unauthorized)?;
    Ok(json!({
        "project_id": project,
        "root_ref": root,
        "configured": false,
        "bound": true,
        "binding_mode": "dynamic_folder",
        "current_session_rebound": false,
        "next_step": "Folder is bound dynamically for this container. Existing conversations keep their original enrollment; start a fresh conversation in this folder (Codex, Claude, or Gemini) to enroll with binding_source=\"folder\", file reservations, and work_source_capture."
    }))
}

fn check_existing(
    folder: Option<&FolderGrant>,
    project: &str,
    fingerprint: &[u8],
) -> Result<(), Error> {
    if let Some(folder) = folder
        && (folder.project_id != project || !folder.usable(fingerprint))
    {
        return Err(Error::Conflict);
    }
    Ok(())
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
