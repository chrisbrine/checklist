use super::{Caller, recognise::Found};
use checklist_container_folder::{ContainerWorkspace, FolderState};
use checklist_domain::identity::{BrokerBinding, Digest, KeyPurpose};
use checklist_store_core::Error;
use checklist_store_identity::pairing::{current_key, live_issuer};
use serde_json::Value;
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
pub(super) struct GrantScope {
    pub(super) permission: String,
    pub(super) capabilities: Value,
}

#[derive(Clone, sqlx::FromRow)]
pub(super) struct FolderGrant {
    pub(super) id: String,
    pub(super) machine_id: String,
    pub(super) project_id: String,
    pub(super) root_ref: String,
    pub(super) fingerprint: Vec<u8>,
    pub(super) folder_key: Option<String>,
    pub(super) folder_path: Option<String>,
    pub(super) revoked: bool,
    pub(super) live: bool,
    /// The asking issuer can reach the project, whatever became of this binding.
    pub(super) open: bool,
    /// Microseconds since 1970; only read for a binding without a key.
    pub(super) first_session: Option<i64>,
}

impl FolderGrant {
    /// The binding as its conversations attested it.
    pub(super) fn binding(&self, fallback: &BrokerBinding) -> Result<BrokerBinding, Error> {
        let mut binding = fallback.clone();
        binding.workspace_id.clone_from(&self.id);
        binding.root_ref.clone_from(&self.root_ref);
        binding.root_fingerprint = Digest::from_slice(&self.fingerprint)?;
        Ok(binding)
    }

    pub(super) async fn verify_peer(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        request: &ContainerWorkspace,
    ) -> Result<(), Error> {
        let peer = &self.machine_id;
        if caller.machine == peer {
            return Ok(());
        }
        let proof = request
            .peers
            .iter()
            .find(|proof| proof.issuer == *peer)
            .ok_or(Error::Unauthorized)?;
        let issuer = live_issuer(db, peer, false).await?;
        let key = current_key(db, peer, issuer.generation, KeyPurpose::MachineAttestation).await?;
        let recipient = (caller.machine, caller.generation);
        let payload =
            request.peer_payload(caller.installation, (peer, issuer.generation), recipient)?;
        key.verify_canonical(&payload, &proof.signature)
            .map_err(|_| Error::Unauthorized)?;
        verify_physical_host(db, caller.machine, peer).await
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

/// Store the folder's key with bindings that fit it, or take away a key that this host cannot
/// read any more. Their name stays, so conversations and a rolled back host still find them.
pub(super) async fn set_key(
    db: &mut PgConnection,
    found: &Found<'_>,
    ids: &[&str],
) -> Result<(), Error> {
    let observed = &found.observed;
    if observed.folder.lasting.is_none() {
        return Ok(());
    }
    sqlx::query(
        "UPDATE checklist.workspace_grants SET folder_key=$2,folder_path=$3
         WHERE id=ANY($1) AND revoked_at IS NULL
           AND (folder_key,folder_path) IS DISTINCT FROM ($2::text,$3::text)",
    )
    .bind(ids)
    .bind(&observed.key)
    .bind(observed.key.as_ref().map(|_| &observed.folder.path))
    .execute(db)
    .await?;
    Ok(())
}

/// Give the issuer its own binding, because a sibling issuer in its container proves one. The
/// inner error says why it gets none.
pub(super) async fn follow_sibling(
    db: &mut PgConnection,
    caller: Caller<'_>,
    request: &ContainerWorkspace,
    found: &Found<'_>,
    (project, scope): (&str, GrantScope),
) -> Result<Result<FolderGrant, FolderState>, Error> {
    let sibling = found
        .sibling(&request.peers, project)
        .ok_or(Error::Conflict)?;
    sibling.verify_peer(db, caller, request).await?;
    let machine = caller.machine;
    if found.movable(machine, project).is_none() && found.name_taken(machine) {
        return Ok(Err(FolderState::NotRecognised));
    }
    let target = (machine, project);
    let row = attach(db, target, &request.fallback, scope, found, Some(sibling)).await?;
    Ok(row.ok_or(FolderState::ProjectClosed))
}

/// Give the issuer its own binding of the folder for `project`: move its earlier one here,
/// or add a row. `source` is the sibling's binding that it follows.
pub(super) async fn attach(
    db: &mut PgConnection,
    (machine, project): (&str, &str),
    fallback: &BrokerBinding,
    scope: GrantScope,
    found: &Found<'_>,
    source: Option<&FolderGrant>,
) -> Result<Option<FolderGrant>, Error> {
    if let Some(row) = found.movable(machine, project) {
        set_key(db, found, &[&row.id]).await?;
        return Ok(Some(row.clone()));
    }
    if found.name_taken(machine) {
        return Err(Error::Conflict);
    }
    let observed = &found.observed;
    let digest = match &observed.key {
        Some(key) => Digest::canonical(&(&observed.name, key, machine))?,
        None => Digest::canonical(&(&observed.name, machine))?,
    };
    let stored: Option<String> = sqlx::query_scalar(include_str!("attach.sql"))
        .bind(machine)
        .bind(project)
        .bind(&observed.name)
        .bind(observed.fingerprint.as_bytes())
        .bind(&fallback.binding_scope)
        .bind(format!("container-workspace:{digest}"))
        .bind(&scope.permission)
        .bind(&scope.capabilities)
        .bind(source.map(|found| found.id.as_str()))
        .bind(&observed.key)
        .bind(observed.key.as_ref().map(|_| &observed.folder.path))
        .fetch_optional(&mut *db)
        .await?;
    let Some(id) = stored else {
        return Ok(None);
    };
    if source.is_some() {
        propagate(db, (machine, project), &id).await?;
    }
    Ok(Some(FolderGrant {
        id,
        machine_id: machine.to_owned(),
        project_id: project.to_owned(),
        root_ref: observed.name.clone(),
        fingerprint: observed.fingerprint.as_bytes().to_vec(),
        folder_key: observed.key.clone(),
        folder_path: None,
        revoked: false,
        live: true,
        open: true,
        first_session: None,
    }))
}

/// CL-903: a sibling's new folder also opens the project to its running conversations.
async fn propagate(
    db: &mut PgConnection,
    (machine, project): (&str, &str),
    workspace: &str,
) -> Result<(), Error> {
    let granted: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM checklist.project_grants
         WHERE project_id=$1 AND issuer_id=$2 AND workspace_id=$3 AND revoked_at IS NULL)",
    )
    .bind(project)
    .bind(machine)
    .bind(workspace)
    .fetch_one(&mut *db)
    .await?;
    if granted {
        sqlx::query("SELECT checklist.add_container_session_projects($1,$2,NULL,false)")
            .bind(machine)
            .bind(project)
            .execute(db)
            .await?;
    }
    Ok(())
}
