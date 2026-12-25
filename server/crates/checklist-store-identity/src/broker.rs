mod commands;
mod enrollment;
mod physical_host;

pub use commands::{
    AgentEnroll, MachineIdentity, MachineProof, SetupChallenge, SetupFinish, agent_spec, setup_spec,
};
pub use enrollment::{
    enrollment_target, grant_setup_project, native_key, same_native_scope, verify_parent,
};

use super::{
    json,
    pairing::{current_key, live_issuer},
    stored,
};
use checklist_domain::identity::{
    Audience, BrokerBinding, Envelope, KeyPurpose, MachineApproval, Signature,
};
use checklist_store_core::Error;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::BTreeSet;

#[derive(sqlx::FromRow)]
pub struct Workspace {
    pub project_id: String,
    pub workspace_revision: i64,
    pub machine_grant_generation: i64,
    pub capabilities: Value,
    pub permission: String,
    providers: Value,
}

struct BrokerRecord {
    machine_id: String,
    machine_generation: i64,
    workspace_revision: i64,
    machine_grant_generation: i64,
    attestation: Value,
}

/// Take before project work fences and existing machine, broker and scope rows.
/// Pairing also takes this before the owner-state row for fingerprint registration.
pub async fn lock_container_project_grants(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("SELECT checklist.lock_container_project_grants()")
        .execute(db)
        .await?;
    Ok(())
}

pub(super) async fn install_machine(
    db: &mut PgConnection,
    id: &str,
    approval: &MachineApproval,
) -> Result<(), Error> {
    install_machine_record(db, id, approval).await?;
    for workspace in &approval.workspaces {
        insert_machine_workspace(db, id, workspace).await?;
        sqlx::query!(
            "INSERT INTO checklist.identity_workspace_capabilities(workspace_id, capabilities) VALUES ($1,$2)",
            &workspace.id, json(&workspace.capabilities)?,
        ).execute(&mut *db).await?;
    }
    sqlx::query(include_str!("broker/approved_projects.sql"))
        .bind(id)
        .execute(&mut *db)
        .await?;
    if approval.all_projects {
        sqlx::query("SELECT checklist.add_all_project_machine_grants($1,NULL,false)")
            .bind(id)
            .execute(&mut *db)
            .await?;
    }
    Ok(())
}

async fn install_machine_record(
    db: &mut PgConnection,
    id: &str,
    approval: &MachineApproval,
) -> Result<(), Error> {
    sqlx::query("INSERT INTO checklist.identity_machines (issuer_id,providers,all_projects) VALUES ($1,$2,$3)")
    .bind(id)
    .bind(json(&approval.providers)?)
    .bind(approval.all_projects)
    .execute(&mut *db)
    .await?;
    if let Some(host) = &approval.host {
        physical_host::record(db, id, host).await?;
    }
    Ok(())
}

pub async fn machine_workspace(
    db: &mut PgConnection,
    machine: &str,
    binding: &BrokerBinding,
) -> Result<Workspace, Error> {
    let workspace = sqlx::query_as::<_, Workspace>(
        "SELECT w.project_id::text AS project_id, w.revision::bigint AS workspace_revision,
                g.generation::bigint AS machine_grant_generation, w.permission,
                m.providers::jsonb AS providers,
                checklist.capability_intersection(a.capabilities,g.capabilities) AS capabilities
           FROM checklist.identity_machines m
           JOIN checklist.workspace_grants w ON w.machine_id=m.issuer_id
           JOIN checklist.identity_workspace_capabilities a ON a.workspace_id=w.id
           JOIN checklist.project_grants g ON g.project_id=w.project_id AND g.issuer_id=m.issuer_id
           WHERE m.issuer_id=$1 AND w.id=$2 AND w.root_ref=$3 AND w.root_fingerprint=$4
             AND w.binding_scope=$5 AND w.revoked_at IS NULL AND g.revoked_at IS NULL
             AND (g.workspace_id IS NULL OR g.workspace_id=w.id)
           FOR SHARE OF m,w,a,g",
    )
    .bind(machine)
    .bind(&binding.workspace_id)
    .bind(&binding.root_ref)
    .bind(binding.root_fingerprint.as_bytes())
    .bind(&binding.binding_scope)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)?;
    let providers: BTreeSet<String> = stored(workspace.providers.clone())?;
    if !providers.contains(&binding.provider) {
        return Err(Error::Unauthorized);
    }
    Ok(workspace)
}

async fn broker_record(
    db: &mut PgConnection,
    session: &str,
    generation: i64,
) -> Result<BrokerRecord, Error> {
    sqlx::query_as!(
        BrokerRecord,
        r#"SELECT s.machine_id::text AS "machine_id!", b.machine_generation::bigint AS "machine_generation!",
                  b.workspace_revision::bigint AS "workspace_revision!",
                  b.machine_grant_generation::bigint AS "machine_grant_generation!",
                  b.attestation::jsonb AS "attestation!"
           FROM checklist.identity_broker_sessions b JOIN checklist.sessions s ON s.id=b.session_id
           WHERE s.id=$1 AND s.machine_id IS NOT NULL AND s.authorization_generation=$2
             AND s.state='active' AND s.ended_at IS NULL FOR SHARE OF b,s"#,
        session, generation,
    ).fetch_optional(db).await?.ok_or(Error::Unauthorized)
}

pub struct BrokerBindingSnapshot {
    pub machine_id: String,
    pub machine_generation: i64,
    pub workspace_revision: i64,
    pub machine_grant_generation: i64,
    pub binding: BrokerBinding,
}

pub async fn prior_broker_binding(
    db: &mut PgConnection,
    session: &str,
    generation: i64,
) -> Result<BrokerBindingSnapshot, Error> {
    let record = broker_record(db, session, generation).await?;
    Ok(BrokerBindingSnapshot {
        machine_id: record.machine_id,
        machine_generation: record.machine_generation,
        workspace_revision: record.workspace_revision,
        machine_grant_generation: record.machine_grant_generation,
        binding: stored(record.attestation)?,
    })
}

pub fn verify_broker_session<'a>(
    db: &'a mut PgConnection,
    session: &'a str,
    generation: i64,
    expected_machine: Option<&'a str>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<BrokerBinding, Error>> + Send + 'a>> {
    Box::pin(async move {
        let bound = broker_record(db, session, generation).await?;
        if expected_machine.is_some_and(|machine| machine != bound.machine_id) {
            return Err(Error::Unauthorized);
        }
        let machine = live_issuer(db, &bound.machine_id, false).await?;
        if machine.kind != Audience::Machine.issuer_kind()
            || machine.generation != bound.machine_generation
        {
            return Err(Error::Unauthorized);
        }
        let attestation: BrokerBinding = stored(bound.attestation)?;
        let workspace = machine_workspace(db, &bound.machine_id, &attestation).await?;
        if bound.workspace_revision != workspace.workspace_revision
            || bound.machine_grant_generation != workspace.machine_grant_generation
        {
            return Err(Error::Unauthorized);
        }
        let live_grant = sqlx::query_scalar!(
            r#"SELECT generation::bigint AS "generation!" FROM checklist.project_grants
           WHERE project_id=$1 AND issuer_id=$2 AND workspace_id=$3 AND revoked_at IS NULL FOR SHARE"#,
            &workspace.project_id, session, &attestation.workspace_id,
        ).fetch_optional(db).await?;
        if live_grant.is_none() {
            return Err(Error::Unauthorized);
        }
        Ok(attestation)
    })
}

pub(super) async fn verify_agent_refresh(
    db: &mut PgConnection,
    session: &str,
    binding: &BrokerBinding,
    envelope: &Envelope,
    signature: &Signature,
) -> Result<(), Error> {
    let issuer = live_issuer(db, session, false).await?;
    let record = broker_record(db, session, issuer.generation).await?;
    // The signature must come from the current trusted machine attestor. The
    // calling shim has no signing authority or access to these credentials.
    if stored::<BrokerBinding>(record.attestation)? != *binding {
        return Err(Error::Unauthorized);
    }
    current_key(
        db,
        &record.machine_id,
        record.machine_generation,
        KeyPurpose::MachineAttestation,
    )
    .await?
    .verify(envelope, signature)
    .map_err(|_| Error::Unauthorized)
}

pub use checklist_store_core::agent_actions::workspace_permits;

async fn insert_machine_workspace(
    db: &mut PgConnection,
    id: &str,
    workspace: &checklist_domain::identity::WorkspaceApproval,
) -> Result<(), Error> {
    sqlx::query!(
        "INSERT INTO checklist.workspace_grants
             (id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission)
             VALUES ($1,$2,$3,1,$4,$5,$6,$7)",
        &workspace.id,
        &workspace.project_id,
        id,
        &workspace.root_ref,
        &workspace.root_fingerprint.as_bytes()[..],
        &workspace.binding_scope,
        workspace.permission.as_str(),
    )
    .execute(&mut *db)
    .await?;
    Ok(())
}
