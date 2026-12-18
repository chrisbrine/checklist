use super::*;
use checklist_store_triage::SessionAuthorityChange;
type BoundSession = (String, i64, Option<SessionAuthorityChange>);

pub(super) async fn bind_session(
    db: &mut PgConnection, machine: &str, machine_generation: i64,
    binding: &BrokerBinding, workspace: &Workspace, discovered: Option<&str>,
) -> Result<BoundSession, Error> {
    let native_key = native_key(binding)?;
    let existing = lock_native_scope(db, machine, binding, &native_key).await?;
    if existing.as_deref() != discovered {
        return Err(checklist_store_triage::retry_discovery(db).await);
    }
    let (mut result, carry_generations) = if let Some(session) = existing {
        reenroll_session(db, (machine, machine_generation), binding, workspace, session).await?
    } else {
        (create_session(db, machine, binding, &native_key).await?, None)
    };
    let full_worker = persist_binding(db, machine_generation, binding, workspace, &result.0, carry_generations).await?;
    if let Some(SessionAuthorityChange::Reenrolled { preserve_binding, .. }) = &mut result.2 {
        let can_orchestrate = binding.roles.contains("orchestrator")
            || (binding.roles.contains("worker") && full_worker);
        *preserve_binding = *preserve_binding && can_orchestrate;
    }
    Ok(result)
}

async fn lock_native_scope(
    db: &mut PgConnection, machine: &str, binding: &BrokerBinding, native_key: &str,
) -> Result<Option<String>, Error> {
    // Serialize on the full verified native identity across machines. A
    // cross-lineage move needs an independent continuity decision.
    let exclusion_key = Digest::canonical(&(&binding.provider, &native_key, &binding.subagent))?;
    let lock = i64::from_be_bytes(exclusion_key.as_bytes()[..8].try_into().expect("fixed digest"))
        ^ 0x434c_4e41_5449_5645;
    sqlx::query!("SELECT pg_advisory_xact_lock($1)", lock).execute(&mut *db).await?;
    let lineage = sqlx::query_scalar!(
        r#"SELECT DISTINCT issuer_lineage_id::text AS "lineage!"
           FROM checklist.native_conversations
           WHERE provider=$1 AND native_conversation_id=$2 AND native_subagent_id IS NOT DISTINCT FROM $3
           LIMIT 2"#,
        &binding.provider, &native_key, binding.subagent.as_deref(),
    ).fetch_all(&mut *db).await?;
    if lineage.iter().any(|lineage| lineage != machine) {
        return Err(Error::Unauthorized);
    }
    let existing = sqlx::query_scalar!(
        r#"SELECT session_id::text AS "session_id!" FROM checklist.native_conversations
           WHERE issuer_lineage_id=$1 AND provider=$2 AND native_conversation_id=$3
             AND native_subagent_id IS NOT DISTINCT FROM $4 FOR UPDATE"#,
        machine, &binding.provider, &native_key, binding.subagent.as_deref(),
    ).fetch_optional(&mut *db).await?;
    Ok(existing)
}

async fn reenroll_session(
    db: &mut PgConnection, (machine, machine_generation): (&str, i64),
    binding: &BrokerBinding, workspace: &Workspace, session: String,
) -> Result<(BoundSession, Option<(i64, i64)>), Error> {
    let issuer = live_issuer(db, &session, true).await?;
    let prior = prior_broker_binding(db, &session, issuer.generation).await?;
    // The same canonical conversation may enroll again against its original root.
    if prior.machine_id != machine || !same_native_scope(&prior, binding) {
        return Err(Error::Unauthorized);
    }
    let generation = issuer.generation.checked_add(1).ok_or(Error::Conflict)?;
    let same_authority = prior.binding == *binding
        && prior.workspace_revision == workspace.workspace_revision
        && prior.machine_grant_generation == workspace.machine_grant_generation;
    let carry = same_authority && prior.machine_generation == machine_generation;
    if carry {
        sqlx::query(include_str!("carry_attempts.sql"))
            .bind(&session).bind(issuer.generation).bind(generation).execute(&mut *db).await?;
    }
    sqlx::query!("UPDATE checklist.issuer_bindings SET generation=$2 WHERE id=$1", &session, generation)
        .execute(&mut *db).await?;
    sqlx::query!(
            "UPDATE checklist.sessions SET authorization_generation=$2,revision=revision+1,last_seen=clock_timestamp()
             WHERE id=$1",
            &session, generation,
        ).execute(&mut *db).await?;
    checklist_store_identity_service::assembly::reenrollment::finish_reenrollment(db, &session, generation).await?;
    let change = SessionAuthorityChange::Reenrolled {
        prior_generation: issuer.generation, new_generation: generation, preserve_binding: same_authority,
    };
    Ok(((session, generation, Some(change)), carry.then_some((issuer.generation, generation))))
}

async fn create_session(
    db: &mut PgConnection, machine: &str, binding: &BrokerBinding, native_key: &str,
) -> Result<BoundSession, Error> {
    let id = Uuid::new_v4().to_string();
    insert_issuer(db, &id, &id, Audience::Agent, None).await?;
    sqlx::query!(
        "INSERT INTO checklist.sessions
             (id,revision,principal,machine_id,parent_session_id,provider,native_installation,
              native_conversation_id,native_subagent_id,authorization_generation,state,last_seen)
             VALUES ($1,1,$1,$2,$3,$4,$5,$6,$7,1,'active',clock_timestamp())",
        &id, machine, binding.parent_session.as_deref(), &binding.provider,
        &binding.native_installation, &binding.conversation, binding.subagent.as_deref(),
    ).execute(&mut *db).await?;
    insert_native_conversation(db, machine, binding, native_key, &id).await?;
    Ok((id, 1, None))
}

async fn persist_binding(
    db: &mut PgConnection, machine_generation: i64, binding: &BrokerBinding,
    workspace: &Workspace, session: &str, carry_generations: Option<(i64, i64)>,
) -> Result<bool, Error> {
    let effective: Option<Value> = sqlx::query_scalar(
        "INSERT INTO checklist.identity_broker_sessions
         (session_id,machine_generation,workspace_id,workspace_revision,machine_grant_generation,attestation)
         VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT(session_id) DO UPDATE
          SET machine_generation=excluded.machine_generation, workspace_revision=excluded.workspace_revision,
              machine_grant_generation=excluded.machine_grant_generation, attestation=excluded.attestation,
              owner_capabilities=CASE WHEN
                identity_broker_sessions.machine_generation=excluded.machine_generation
                AND identity_broker_sessions.workspace_revision=excluded.workspace_revision
                AND identity_broker_sessions.machine_grant_generation=excluded.machine_grant_generation
                AND identity_broker_sessions.attestation=excluded.attestation
                THEN identity_broker_sessions.owner_capabilities END
         RETURNING owner_capabilities",
    )
    .bind(session).bind(machine_generation).bind(&binding.workspace_id)
    .bind(workspace.workspace_revision).bind(workspace.machine_grant_generation)
    .bind(json(binding)?).fetch_one(&mut *db).await?;
    let capabilities = effective.map_or_else(|| json(&binding.capabilities), Ok)?;
    let full = serde_json::json!(["full"]);
    let session_full = capabilities == full && workspace.capabilities == full;
    let grant_full = persist_project_grant(db, binding, workspace, session, capabilities, carry_generations).await?;
    persist_session_projects(db, binding, workspace, session, carry_generations).await?;
    Ok(session_full && grant_full)
}

async fn persist_session_projects(
    db: &mut PgConnection, binding: &BrokerBinding, workspace: &Workspace,
    session: &str, carry_generations: Option<(i64, i64)>,
) -> Result<(), Error> {
    sqlx::query(
        "INSERT INTO checklist.session_projects(project_id,session_id,workspace_id,generation,status,inbox_ordinal)
         VALUES ($1,$2,$3,1,'active',0) ON CONFLICT(project_id,session_id) DO UPDATE
            SET generation=checklist.session_projects.generation+1, workspace_id=excluded.workspace_id, status='active'",
    )
    .bind(&workspace.project_id).bind(session).bind(&binding.workspace_id).execute(&mut *db).await?;
    if !binding.is_container() {
        return Ok(());
    }
    let advanced: Vec<(String, i64, i64)> = sqlx::query_as(include_str!("advance_container_grants.sql"))
        .bind(session).bind(&workspace.project_id).fetch_all(&mut *db).await?;
    if let Some(issuer_gens) = carry_generations {
        for (project_id, old_grant_gen, new_grant_gen) in advanced {
            carry_uploads(db, session, &project_id, issuer_gens, (old_grant_gen, new_grant_gen)).await?;
        }
    }
    sqlx::query("SELECT checklist.add_container_session_projects(NULL,NULL,$1,false)")
        .bind(session).execute(db).await?;
    Ok(())
}

async fn insert_native_conversation(
    db: &mut PgConnection, machine: &str, binding: &BrokerBinding, native_key: &str, id: &str,
) -> Result<(), Error> {
    sqlx::query!(
        "INSERT INTO checklist.native_conversations
             (issuer_lineage_id,provider,native_conversation_id,native_subagent_id,session_id)
             VALUES ($1,$2,$3,$4,$5)",
        machine, &binding.provider, &native_key, binding.subagent.as_deref(), &id,
    ).execute(&mut *db).await?;
    Ok(())
}

async fn persist_project_grant(
    db: &mut PgConnection, binding: &BrokerBinding, workspace: &Workspace,
    session: &str, capabilities: Value, carry_generations: Option<(i64, i64)>,
) -> Result<bool, Error> {
    let prior: Option<(i64, Value)> = if carry_generations.is_some() {
        sqlx::query_as(
            "SELECT generation::bigint, capabilities::jsonb FROM checklist.project_grants
             WHERE project_id=$1 AND issuer_id=$2 AND revoked_at IS NULL AND workspace_id=$3 FOR UPDATE",
        )
        .bind(&workspace.project_id).bind(session).bind(&binding.workspace_id)
        .fetch_optional(&mut *db).await?
    } else {
        None
    };
    // A native re-enrollment cannot reinstate a signed project-grant revocation
    // or replace an existing grant with one carrying extra capabilities.
    let updated: Option<(bool, i64, Value)> = sqlx::query_as(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities)
         VALUES ($1,$2,1,$3,checklist.capability_intersection($4,$5))
         ON CONFLICT (project_id,issuer_id) DO UPDATE
           SET generation=checklist.project_grants.generation+1,
               capabilities=checklist.capability_intersection(checklist.project_grants.capabilities,excluded.capabilities)
           WHERE checklist.project_grants.revoked_at IS NULL AND checklist.project_grants.workspace_id=$3
         RETURNING capabilities = '[\"full\"]'::jsonb, generation::bigint, capabilities::jsonb",
    )
    .bind(&workspace.project_id).bind(session).bind(&binding.workspace_id)
    .bind(&workspace.capabilities).bind(capabilities).fetch_optional(&mut *db).await?;
    let Some((full, new_grant_gen, new_caps)) = updated else { return Err(Error::Unauthorized); };
    if let (Some(issuer_gens), Some((prior_grant_gen, prior_caps))) = (carry_generations, prior)
        && prior_caps == new_caps && new_grant_gen == prior_grant_gen + 1
    {
        carry_uploads(db, session, &workspace.project_id, issuer_gens, (prior_grant_gen, new_grant_gen)).await?;
    }
    Ok(full)
}

async fn carry_uploads(
    db: &mut PgConnection, session: &str, project_id: &str,
    (old_issuer_gen, new_issuer_gen): (i64, i64), (old_grant_gen, new_grant_gen): (i64, i64),
) -> Result<(), Error> {
    sqlx::query(include_str!("carry_uploads.sql"))
        .bind(session).bind(old_issuer_gen).bind(new_issuer_gen)
        .bind(project_id).bind(old_grant_gen).bind(new_grant_gen)
        .execute(db).await?;
    Ok(())
}

pub(super) struct EnrollmentDiscovery {
    pub(super) project: String,
    pub(super) discovered: Option<String>,
    pub(super) fences: Option<checklist_store_triage::SessionWorkFences>,
}

pub(super) async fn discover_enrollment(
    db: &mut PgConnection, machine: &str, binding: &BrokerBinding,
) -> Result<EnrollmentDiscovery, Error> {
    let (project, discovered) = enrollment_target(db, machine, binding).await?;
    let fences = if let Some(session) = discovered.as_deref() {
        Some(checklist_store_triage::lock_session_work(db, session, Some(&project)).await?)
    } else {
        None
    };
    Ok(EnrollmentDiscovery { project, discovered, fences })
}
