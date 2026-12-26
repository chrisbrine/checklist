use checklist_domain::identity::{ContainerWorkspace, Digest, Installation, KeyPurpose};
use checklist_store_core::Error;
use checklist_store_identity::pairing::{current_key, live_issuer};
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

    pub(super) async fn verify_peer(
        &self,
        db: &mut PgConnection,
        caller: (&str, i64),
        installation: Installation,
        request: &ContainerWorkspace,
    ) -> Result<(), Error> {
        let peer = &self.machine_id;
        if caller.0 == peer {
            return Ok(());
        }
        let proof = request
            .peers
            .iter()
            .find(|proof| proof.issuer == *peer)
            .ok_or(Error::Unauthorized)?;
        let issuer = live_issuer(db, peer, false).await?;
        let key = current_key(db, peer, issuer.generation, KeyPurpose::MachineAttestation).await?;
        let payload = request.peer_payload(installation, (peer, issuer.generation), caller)?;
        key.verify_canonical(&payload, &proof.signature)
            .map_err(|_| Error::Unauthorized)?;
        verify_physical_host(db, caller.0, peer).await
    }
}

async fn verify_physical_host(
    db: &mut PgConnection,
    caller: &str,
    peer: &str,
) -> Result<(), Error> {
    let different: bool = sqlx::query_scalar(
        "SELECT EXISTS (
             SELECT FROM checklist.identity_machines caller, checklist.identity_machines peer
             WHERE caller.issuer_id=$1 AND peer.issuer_id=$2
               AND caller.physical_host_id <> peer.physical_host_id
         )",
    )
    .bind(caller)
    .bind(peer)
    .fetch_one(db)
    .await?;
    if different {
        Err(Error::Unauthorized)
    } else {
        Ok(())
    }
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
    propagate_peer: bool,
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
        .fetch_optional(&mut *db)
        .await?;
    if propagate_peer
        && let Some(workspace_id) = stored.as_deref()
        && sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM checklist.project_grants
             WHERE project_id=$1 AND issuer_id=$2 AND workspace_id=$3 AND revoked_at IS NULL)",
        )
        .bind(project)
        .bind(machine)
        .bind(workspace_id)
        .fetch_one(&mut *db)
        .await?
    {
        sqlx::query("SELECT checklist.add_container_session_projects($1,$2,NULL,false)")
            .bind(machine)
            .bind(project)
            .execute(&mut *db)
            .await?;
    }
    Ok(stored)
}
