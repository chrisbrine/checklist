use checklist_domain::identity::{ContainerWorkspace, Digest};
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
pub(super) struct GrantScope {
    pub(super) permission: String,
    pub(super) capabilities: Value,
}

#[derive(sqlx::FromRow)]
pub(super) struct FolderGrant {
    id: String,
    machine_id: String,
    pub(super) project_id: String,
    fingerprint: Vec<u8>,
    revoked: bool,
    live: bool,
}

impl FolderGrant {
    pub(super) fn usable(&self, fingerprint: &[u8]) -> bool {
        self.live && !self.revoked && self.fingerprint == fingerprint
    }

    pub(super) fn own_id(&self, machine: &str) -> Option<&str> {
        (self.machine_id == machine).then_some(&self.id)
    }
}

pub(super) async fn lock(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("SELECT checklist.lock_container_project_grants()")
        .execute(db)
        .await?;
    Ok(())
}

pub(super) async fn find(
    db: &mut PgConnection,
    machine: &str,
    root: &str,
) -> Result<Option<FolderGrant>, Error> {
    let grant = sqlx::query_as(include_str!("find.sql"))
        .bind(machine)
        .bind(root)
        .fetch_optional(db)
        .await?;
    Ok(grant)
}

pub(super) async fn attach(
    db: &mut PgConnection,
    (machine, project, root): (&str, &str, &str),
    request: &ContainerWorkspace,
    scope: GrantScope,
    folder: Option<&FolderGrant>,
) -> Result<Option<String>, Error> {
    if let Some(id) = folder.and_then(|found| found.own_id(machine)) {
        return Ok(Some(id.to_owned()));
    }
    let fingerprint = request.folder.fingerprint(root)?;
    let digest = Digest::canonical(&(root, machine))?;
    let id = format!("container-workspace:{digest}");
    let binding = &request.fallback;
    let stored: Option<String> = sqlx::query_scalar(include_str!("attach.sql"))
        .bind(machine)
        .bind(project)
        .bind(root)
        .bind(fingerprint.as_bytes())
        .bind(&binding.binding_scope)
        .bind(&id)
        .bind(&scope.permission)
        .bind(&scope.capabilities)
        .bind(folder.map(|found| found.id.as_str()))
        .fetch_optional(db)
        .await?;
    Ok(stored)
}
