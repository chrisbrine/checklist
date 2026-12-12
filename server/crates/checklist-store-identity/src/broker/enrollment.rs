use super::{BrokerBindingSnapshot, verify_broker_session};
use crate::{json, pairing::live_issuer, stored};
use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, capabilities_valid, capability_is_full,
};
use checklist_store_core::Error;
use sqlx::PgConnection;
use std::collections::BTreeSet;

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
        || !binding.roles.is_subset(&parent_binding.roles)
    {
        return Err(Error::Unauthorized);
    }
    let (parent_grant, owner_capabilities): (serde_json::Value, Option<serde_json::Value>) =
        sqlx::query_as(
            "SELECT g.capabilities::jsonb,b.owner_capabilities
           FROM checklist.project_grants g
           JOIN checklist.workspace_grants w ON w.project_id=g.project_id
           JOIN checklist.identity_broker_sessions b ON b.session_id=g.issuer_id
           WHERE w.id=$1 AND g.issuer_id=$2 AND g.workspace_id=w.id AND g.revoked_at IS NULL
           FOR SHARE OF g",
        )
        .bind(&binding.workspace_id)
        .bind(parent)
        .fetch_optional(db)
        .await?
        .ok_or(Error::Unauthorized)?;
    let approved = if binding.roles.iter().all(|role| role == "worker") {
        owner_capabilities
            .map(stored)
            .transpose()?
            .unwrap_or(parent_binding.capabilities)
    } else {
        parent_binding.capabilities
    };
    if !covers_delegated_capabilities(&approved, &binding.capabilities, &binding.roles)
        || !covers_delegated_capabilities(
            &stored(parent_grant)?,
            &binding.capabilities,
            &binding.roles,
        )
    {
        return Err(Error::Unauthorized);
    }
    Ok(())
}

fn covers_delegated_capabilities(
    approved: &BTreeSet<String>,
    requested: &BTreeSet<String>,
    roles: &BTreeSet<String>,
) -> bool {
    capabilities_valid(approved)
        && capabilities_valid(requested)
        && (requested.is_subset(approved)
            || (capability_is_full(approved) && roles.iter().all(|role| role == "worker")))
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
    sqlx::query(include_str!("setup_grants.sql"))
        .bind(project_id)
        .bind(machine)
        .bind(&binding.workspace_id)
        .bind(&capabilities)
        .execute(&mut *db)
        .await?;
    sqlx::query("SELECT checklist.add_container_session_projects($1,$2,NULL,false)")
        .bind(machine)
        .bind(project_id)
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

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_domain::identity::FULL_AGENT_CAPABILITY;

    #[test]
    fn delegated_full_never_adds_authority_to_a_narrow_parent() {
        let worker = BTreeSet::from(["worker".into()]);
        let reader = BTreeSet::from(["project_list".into()]);
        let full = BTreeSet::from([FULL_AGENT_CAPABILITY.into()]);
        assert!(covers_delegated_capabilities(&full, &full, &worker));
        assert!(covers_delegated_capabilities(&full, &reader, &worker));
        assert!(covers_delegated_capabilities(&reader, &reader, &worker));
        assert!(!covers_delegated_capabilities(&reader, &full, &worker));
    }

    #[test]
    fn delegated_explicit_caps_cannot_erase_the_parents_full_role_limit() {
        let roles = BTreeSet::from(["reviewer".into(), "worker".into()]);
        let full = BTreeSet::from([FULL_AGENT_CAPABILITY.into()]);
        let explicit = BTreeSet::from(["review_record".into()]);
        assert!(covers_delegated_capabilities(&full, &full, &roles));
        assert!(!covers_delegated_capabilities(&full, &explicit, &roles));
        assert!(covers_delegated_capabilities(&explicit, &explicit, &roles));
    }
}
