use super::{BrokerBindingSnapshot, verify_broker_session};
use crate::{json, pairing::live_issuer, stored};
use checklist_domain::identity::{Audience, BrokerBinding, Digest};
use checklist_store_core::Error;
use sqlx::PgConnection;

pub async fn enrollment_target(
    db: &mut PgConnection,
    machine_id: &str,
    binding: &BrokerBinding,
) -> Result<(String, Option<String>), Error> {
    let enrollment_project: String = sqlx::query_scalar(
        "SELECT project_id::text FROM checklist.workspace_grants WHERE id=$1 AND machine_id=$2",
    )
    .bind(&binding.workspace_id)
    .bind(machine_id)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::Unauthorized)?;
    let native_key = native_key(binding)?;
    let discovered: Option<String> = sqlx::query_scalar(
        "SELECT session_id::text FROM checklist.native_conversations
         WHERE issuer_lineage_id=$1 AND provider=$2 AND native_conversation_id=$3
           AND native_subagent_id IS NOT DISTINCT FROM $4",
    )
    .bind(machine_id)
    .bind(&binding.provider)
    .bind(&native_key)
    .bind(binding.subagent.as_deref())
    .fetch_optional(&mut *db)
    .await?;
    Ok((enrollment_project, discovered))
}

pub async fn verify_parent(
    db: &mut PgConnection,
    machine: &str,
    binding: &BrokerBinding,
) -> Result<(), Error> {
    let Some(parent) = &binding.parent_session else {
        return Ok(());
    };
    let issuer = live_issuer(db, parent, false).await?;
    if issuer.kind != Audience::Agent.issuer_kind() {
        return Err(Error::Unauthorized);
    }
    let parent_binding =
        verify_broker_session(db, parent, issuer.generation, Some(machine)).await?;
    if parent_binding.provider != binding.provider
        || parent_binding.native_installation != binding.native_installation
        || parent_binding.conversation != binding.conversation
        || parent_binding.workspace_id != binding.workspace_id
        || !binding.capabilities.is_subset(&parent_binding.capabilities)
        || !binding.roles.is_subset(&parent_binding.roles)
    {
        return Err(Error::Unauthorized);
    }
    let parent_grant = sqlx::query_scalar!(
        r#"SELECT g.capabilities::jsonb AS "capabilities!"
           FROM checklist.project_grants g
           JOIN checklist.workspace_grants w ON w.project_id=g.project_id
           WHERE w.id=$1 AND g.issuer_id=$2 AND g.workspace_id=w.id AND g.revoked_at IS NULL
           FOR SHARE OF g"#,
        &binding.workspace_id,
        parent,
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)?;
    if !binding.capabilities.is_subset(&stored(parent_grant)?) {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

pub fn same_native_scope(prior: &BrokerBindingSnapshot, current: &BrokerBinding) -> bool {
    let prior = &prior.binding;
    prior.provider == current.provider
        && prior.native_installation == current.native_installation
        && prior.conversation == current.conversation
        && prior.subagent == current.subagent
        && prior.parent_session == current.parent_session
        && prior.workspace_id == current.workspace_id
        && prior.root_ref == current.root_ref
        && prior.root_fingerprint == current.root_fingerprint
        && prior.binding_scope == current.binding_scope
}

pub fn native_key(binding: &BrokerBinding) -> Result<String, Error> {
    Ok(Digest::canonical(&[&binding.native_installation, &binding.conversation])?.to_string())
}

pub async fn grant_setup_project(
    db: &mut PgConnection,
    machine: &str,
    binding: &BrokerBinding,
    project_id: &str,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO checklist.workspace_grants
            (id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission)
            VALUES ($1,$2,$3,1,$4,$5,$6,'write')",
    )
    .bind(&binding.workspace_id)
    .bind(project_id)
    .bind(machine)
    .bind(&binding.root_ref)
    .bind(binding.root_fingerprint.as_bytes())
    .bind(&binding.binding_scope)
    .execute(&mut *db)
    .await?;
    let capabilities = json(&binding.capabilities)?;
    sqlx::query("INSERT INTO checklist.identity_workspace_capabilities(workspace_id,capabilities) VALUES ($1,$2)")
            .bind(&binding.workspace_id).bind(&capabilities).execute(&mut *db).await?;
    sqlx::query(
        "UPDATE checklist.project_grants SET capabilities=$3 WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(project_id)
    .bind(machine)
    .bind(&capabilities)
    .execute(&mut *db)
    .await?;
    // New projects are visible to the installation's one owner principal.
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
            SELECT $1,i.id,1,'{}' FROM checklist.issuer_bindings i
            JOIN checklist.identity_owner_state s ON s.principal=i.principal AND s.initialized
            WHERE i.kind='owner_device' AND i.revoked_at IS NULL",
    )
    .bind(project_id)
    .execute(&mut *db)
    .await?;
    Ok(())
}
