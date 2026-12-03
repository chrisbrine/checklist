use super::challenges::{AGENT_ENROLL, ChallengeSpec, consume};
use super::pairing::{current_key, insert_issuer, live_issuer};
use super::{AuthError, Challenge, Credentials, IdentityService, json, now, stored};
use crate::base::{Error, Lane};
use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, Envelope, KeyPurpose, MachineApproval, Permission, Signature,
    WorkspaceSetup, PROJECT_SETUP, PROJECT_SETUP_METHOD,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

const ENROLL_METHOD: &str = "POST /v1/auth/agents/enroll";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentEnroll {
    pub challenge_id: Uuid,
    pub command_id: Uuid,
    pub binding: BrokerBinding,
    pub signature: Signature,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupChallenge {
    pub setup: WorkspaceSetup,
    pub arguments: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetupFinish {
    pub setup: WorkspaceSetup,
    pub arguments: Value,
    pub challenge_id: Uuid,
    pub signature: Signature,
}

pub(super) struct Workspace {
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

impl IdentityService {
    pub async fn project_setup_challenge(
        &self,
        access: &str,
        request: SetupChallenge,
    ) -> Result<Challenge, AuthError> {
        let (mut db, state) = self.store.begin(Lane::Write).await?;
        let machine = self
            .check_access(&mut db, access, Audience::Machine, state.authority_epoch)
            .await?;
        let spec = setup_spec(
            &mut db,
            &machine,
            &request.setup,
            request.arguments.as_ref(),
        )
        .await?;
        let challenge = self.new_challenge(&mut db, spec).await?;
        db.commit().await?;
        Ok(challenge)
    }

    pub async fn finish_project_setup(
        &self,
        access: &str,
        request: SetupFinish,
    ) -> Result<Value, AuthError> {
        let (mut db, state) = self.store.begin(Lane::Write).await?;
        let epoch = state.authority_epoch;
        let machine = self
            .check_access(&mut db, access, Audience::Machine, epoch)
            .await?;
        // The machine row serializes two setup attempts before either can
        // claim an unused workspace. Ordinary enrollments use existing grants.
        let _: String = sqlx::query_scalar(
            "SELECT issuer_id::text FROM checklist.identity_machines WHERE issuer_id=$1 FOR UPDATE",
        )
        .bind(&machine.id)
        .fetch_one(&mut *db)
        .await?;
        let spec = setup_spec(&mut db, &machine, &request.setup, Some(&request.arguments)).await?;
        let command = spec.command_id.ok_or(Error::InvalidInput)?;
        let row = self
            .challenge_row(&mut db, request.challenge_id, epoch, Some(&machine.id))
            .await?;
        let envelope = self.bound_envelope(&row, request.challenge_id, &spec, command)?;
        current_key(
            &mut db,
            &machine.id,
            machine.generation,
            KeyPurpose::MachineAttestation,
        )
        .await?
        .verify(&envelope, &request.signature)
        .map_err(|_| Error::Unauthorized)?;
        let replay: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.auth_challenges c
             JOIN checklist.identity_challenge_bindings b ON b.challenge_id=c.id
             WHERE c.issuer_id=$1 AND c.purpose=$2 AND b.command_id=$3 AND c.used_at IS NOT NULL)",
        )
        .bind(&machine.id)
        .bind(PROJECT_SETUP)
        .bind(command)
        .fetch_one(&mut *db)
        .await?;
        if replay {
            return Err(Error::Unauthorized.into());
        }
        consume(&mut db, request.challenge_id).await?;

        let mut binding = request.setup.binding;
        binding.roles.retain(|role| role == "worker");
        let mut arguments = request.arguments;
        let fields = arguments.as_object_mut().ok_or(Error::InvalidInput)?;
        fields.remove("root_path");
        fields.remove("command_id");
        let actor = crate::projects::Actor {
            principal: machine.principal.clone(),
            issuer: machine.id.clone(),
            generation: machine.generation,
            key_version: self.key_version,
            proof: None,
            command_id: command.to_string(),
        };
        let mut events = Vec::new();
        let project = crate::projects::create(&mut db, &arguments, &actor, &mut events)
            .await
            .map_err(|error| match error {
                crate::projects::Fault::Store(error) => error,
                crate::projects::Fault::Rule(_, _) => Error::InvalidInput,
            })?;
        let project_id = project["id"].as_str().ok_or(Error::Conflict)?;
        sqlx::query(
            "INSERT INTO checklist.workspace_grants
            (id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission)
            VALUES ($1,$2,$3,1,$4,$5,$6,'write')",
        )
        .bind(&binding.workspace_id)
        .bind(project_id)
        .bind(&machine.id)
        .bind(&binding.root_ref)
        .bind(binding.root_fingerprint.as_bytes())
        .bind(&binding.binding_scope)
        .execute(&mut *db)
        .await?;
        let capabilities = json(&binding.capabilities)?;
        sqlx::query("INSERT INTO checklist.identity_workspace_capabilities(workspace_id,capabilities) VALUES ($1,$2)")
            .bind(&binding.workspace_id).bind(&capabilities).execute(&mut *db).await?;
        sqlx::query("UPDATE checklist.project_grants SET capabilities=$3 WHERE project_id=$1 AND issuer_id=$2")
            .bind(project_id).bind(&machine.id).bind(&capabilities).execute(&mut *db).await?;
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
        let workspace = machine_workspace(&mut db, &machine.id, &binding).await?;
        let (session, generation, _) = bind_session(
            &mut db,
            &machine.id,
            machine.generation,
            &binding,
            &workspace,
            None,
        )
        .await?;
        for event in &mut events {
            event.actor = session.clone();
        }
        let credentials = self
            .issue_family(&mut db, epoch, Audience::Agent, &session, generation)
            .await?;
        crate::base::mark_semantic(&mut db).await?;
        crate::events::finish_transaction(db, events, false).await?;
        Ok(json!({"project":project,"credentials":credentials}))
    }

    pub async fn agent_challenge(
        &self,
        machine_access: &str,
        binding: &BrokerBinding,
    ) -> Result<Challenge, AuthError> {
        binding.validate().map_err(Error::from)?;
        let (mut tx, installation) = self.store.begin(Lane::Write).await?;
        let epoch = installation.authority_epoch;
        let machine = self
            .check_access(&mut tx, machine_access, Audience::Machine, epoch)
            .await?;
        let workspace = machine_workspace(&mut tx, &machine.id, binding).await?;
        let spec = agent_spec(
            &machine.id,
            machine.generation,
            epoch,
            binding,
            &workspace,
            now(&mut tx).await?,
        )?;
        let challenge = self.new_challenge(&mut tx, spec).await?;
        tx.commit().await?;
        Ok(challenge)
    }

    pub async fn enroll_agent(
        &self,
        machine_access: &str,
        request: AgentEnroll,
    ) -> Result<Credentials, AuthError> {
        request.binding.validate().map_err(Error::from)?;
        let principal = self.authenticate(machine_access, Audience::Machine).await?;
        match self.enroll_agent_once(machine_access, &request, &principal.id).await {
            Err(AuthError::Store(error)) if error.sqlstate() == Some("40001") => {
                self.enroll_agent_once(machine_access, &request, &principal.id).await
            }
            result => result,
        }
    }

    async fn enroll_agent_once(
        &self,
        machine_access: &str,
        request: &AgentEnroll,
        machine_id: &str,
    ) -> Result<Credentials, AuthError> {
        let (mut tx, installation) = self.store.begin(Lane::Write).await?;
        let epoch = installation.authority_epoch;
        let binding = &request.binding;
        let enrollment_project: String = sqlx::query_scalar(
            "SELECT project_id::text FROM checklist.workspace_grants WHERE id=$1 AND machine_id=$2",
        )
        .bind(&binding.workspace_id)
        .bind(machine_id)
        .fetch_optional(&mut *tx)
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
        .fetch_optional(&mut *tx)
        .await?;
        let fences = if let Some(session) = discovered.as_deref() {
            Some(crate::triages::lock_session_work(&mut tx, session, Some(&enrollment_project)).await?)
        } else {
            None
        };
        let machine = self
            .check_access(&mut tx, machine_access, Audience::Machine, epoch)
            .await?;
        if machine.id != machine_id {
            return Err(Error::Unauthorized.into());
        }
        let workspace = machine_workspace(&mut tx, &machine.id, binding).await?;
        if workspace.project_id != enrollment_project {
            return Err(crate::triages::retry_discovery(&mut tx).await.into());
        }
        let spec = agent_spec(
            &machine.id,
            machine.generation,
            epoch,
            binding,
            &workspace,
            now(&mut tx).await?,
        )?;
        let challenge = self
            .challenge_row(&mut tx, request.challenge_id, epoch, Some(&machine.id))
            .await?;
        let envelope =
            self.bound_envelope(&challenge, request.challenge_id, &spec, request.command_id)?;
        current_key(
            &mut tx,
            &machine.id,
            machine.generation,
            KeyPurpose::MachineAttestation,
        )
        .await?
        .verify(&envelope, &request.signature)
        .map_err(|_| Error::Unauthorized)?;
        verify_parent(&mut tx, &machine.id, binding).await?;
        consume(&mut tx, request.challenge_id).await?;
        let (session, generation, authority_change) = bind_session(
            &mut tx,
            &machine.id,
            machine.generation,
            binding,
            &workspace,
            discovered.as_deref(),
        )
        .await?;
        let credentials = self
            .issue_family(&mut tx, epoch, Audience::Agent, &session, generation)
            .await?;
        let events = match (fences, authority_change) {
            (Some(fences), Some(change)) => crate::triages::reconcile_session_authority(
                &mut tx,
                &fences,
                crate::triages::WorkAttribution {
                    principal: &machine.principal,
                    session: Some((&session, generation)),
                    owner_proof: None,
                },
                change,
            ).await?,
            (None, None) => Vec::new(),
            _ => return Err(Error::Conflict.into()),
        };
        crate::base::mark_semantic(&mut tx).await?;
        crate::events::finish_transaction(tx, events, false).await?;
        Ok(credentials)
    }
}

async fn setup_spec<'a>(
    db: &mut PgConnection,
    machine: &'a super::Subject,
    setup: &WorkspaceSetup,
    arguments: Option<&Value>,
) -> Result<ChallengeSpec<'a>, Error> {
    setup.validate()?;
    let binding = &setup.binding;
    let command_id = arguments
        .map(|args| {
            let fields = args.as_object().ok_or(Error::InvalidInput)?;
            if fields.keys().any(|key| {
                !matches!(
                    key.as_str(),
                    "command_id" | "name" | "key_prefix" | "root_path" | "icon" | "accent"
                )
            }) || fields.values().any(|value| !value.is_string())
                || !args["name"].is_string()
            {
                return Err(Error::InvalidInput);
            }
            if fields
                .get("root_path")
                .is_some_and(|root| root != &setup.workspace_path)
            {
                return Err(Error::Unauthorized);
            }
            args["command_id"]
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
                .filter(|id| !id.is_nil())
                .ok_or(Error::InvalidInput)
        })
        .transpose()?;
    let free: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.identity_machines WHERE issuer_id=$1 AND providers ? $2)
         AND NOT EXISTS(SELECT FROM checklist.workspace_grants
             WHERE id=$3 OR (machine_id=$1 AND (root_ref=$4 OR root_fingerprint=$5)))
         AND NOT EXISTS(SELECT FROM checklist.native_conversations
             WHERE provider=$2 AND native_conversation_id=$6 AND native_subagent_id IS NULL)",
    ).bind(&machine.id).bind(&binding.provider).bind(&binding.workspace_id).bind(&binding.root_ref)
        .bind(binding.root_fingerprint.as_bytes()).bind(native_key(binding)?).fetch_one(&mut *db).await?;
    if !free {
        return Err(Error::Unauthorized);
    }
    Ok(ChallengeSpec {
        epoch: machine.epoch,
        issuer_id: &machine.id,
        issuer_exists: true,
        generation: machine.generation,
        purpose: PROJECT_SETUP,
        method: PROJECT_SETUP_METHOD,
        project: None,
        grant_generation: None,
        command_id,
        digest: setup.digest(arguments)?,
        enrollment: None,
        expires: now(db).await? + Duration::seconds(60),
    })
}

fn agent_spec<'a>(
    machine: &'a str,
    generation: i64,
    epoch: i64,
    binding: &BrokerBinding,
    workspace: &Workspace,
    now: OffsetDateTime,
) -> Result<ChallengeSpec<'a>, Error> {
    Ok(ChallengeSpec {
        epoch,
        issuer_id: machine,
        issuer_exists: true,
        generation,
        purpose: AGENT_ENROLL,
        method: ENROLL_METHOD,
        project: None,
        grant_generation: None,
        command_id: None,
        digest: Digest::canonical(&json!({
            "audience": Audience::Agent, "binding": binding, "project_id": workspace.project_id,
            "workspace_revision": workspace.workspace_revision.to_string(),
            "machine_grant_generation": workspace.machine_grant_generation.to_string(),
            "workspace_permission": workspace.permission,
        }))?,
        enrollment: None,
        expires: now + Duration::seconds(60),
    })
}

pub(super) async fn install_machine(
    db: &mut PgConnection,
    id: &str,
    approval: &MachineApproval,
) -> Result<(), Error> {
    sqlx::query!(
        "INSERT INTO checklist.identity_machines (issuer_id,providers) VALUES ($1,$2)",
        id,
        json(&approval.providers)?,
    )
    .execute(&mut *db)
    .await?;
    let mut projects = std::collections::BTreeMap::<&str, BTreeSet<&str>>::new();
    for workspace in &approval.workspaces {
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
        // Several approved physical roots may point at the same project.
        projects
            .entry(&workspace.project_id)
            .or_default()
            .extend(workspace.capabilities.iter().map(String::as_str));
        sqlx::query!(
            "INSERT INTO checklist.identity_workspace_capabilities(workspace_id, capabilities) VALUES ($1,$2)",
            &workspace.id, json(&workspace.capabilities)?,
        ).execute(&mut *db).await?;
    }
    for (project, capabilities) in projects {
        sqlx::query!(
            "INSERT INTO checklist.project_grants (project_id,issuer_id,generation,capabilities)
             VALUES ($1,$2,1,$3)",
            project,
            id,
            json(&capabilities)?,
        )
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}

async fn machine_workspace(
    db: &mut PgConnection,
    machine: &str,
    binding: &BrokerBinding,
) -> Result<Workspace, Error> {
    let workspace = sqlx::query_as!(
        Workspace,
        r#"SELECT w.project_id::text AS "project_id!", w.revision::bigint AS "workspace_revision!",
                  g.generation::bigint AS "machine_grant_generation!", w.permission,
                  m.providers::jsonb AS "providers!",
                  (SELECT COALESCE(jsonb_agg(c.capability ORDER BY c.capability), '[]'::jsonb)
                     FROM jsonb_array_elements_text(a.capabilities) AS c(capability)
                     WHERE g.capabilities ? c.capability) AS "capabilities!"
           FROM checklist.identity_machines m
           JOIN checklist.workspace_grants w ON w.machine_id=m.issuer_id
           JOIN checklist.identity_workspace_capabilities a ON a.workspace_id=w.id
           JOIN checklist.project_grants g ON g.project_id=w.project_id AND g.issuer_id=m.issuer_id
           WHERE m.issuer_id=$1 AND w.id=$2 AND w.root_ref=$3 AND w.root_fingerprint=$4
             AND w.binding_scope=$5 AND w.revoked_at IS NULL AND g.revoked_at IS NULL
             AND (g.workspace_id IS NULL OR g.workspace_id=w.id)
           FOR SHARE OF m,w,a,g"#,
        machine,
        &binding.workspace_id,
        &binding.root_ref,
        &binding.root_fingerprint.as_bytes()[..],
        &binding.binding_scope,
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unauthorized)?;
    let providers: BTreeSet<String> = stored(workspace.providers.clone())?;
    if !providers.contains(&binding.provider) {
        return Err(Error::Unauthorized);
    }
    Ok(workspace)
}

async fn verify_parent(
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

async fn bind_session(
    db: &mut PgConnection,
    machine: &str,
    machine_generation: i64,
    binding: &BrokerBinding,
    workspace: &Workspace,
    discovered: Option<&str>,
) -> Result<(String, i64, Option<crate::triages::SessionAuthorityChange>), Error> {
    let native_key = native_key(binding)?;
    // Serialize on the full verified native identity across machines. A
    // cross-lineage move needs an independent continuity decision.
    let exclusion_key = Digest::canonical(&(&binding.provider, &native_key, &binding.subagent))?;
    let lock = i64::from_be_bytes(
        exclusion_key.as_bytes()[..8]
            .try_into()
            .expect("fixed digest"),
    ) ^ 0x434c_4e41_5449_5645;
    sqlx::query!("SELECT pg_advisory_xact_lock($1)", lock)
        .execute(&mut *db)
        .await?;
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
        machine,
        &binding.provider,
        &native_key,
        binding.subagent.as_deref(),
    )
    .fetch_optional(&mut *db)
    .await?;
    if existing.as_deref() != discovered {
        return Err(crate::triages::retry_discovery(db).await);
    }
    let (session, generation, change) = if let Some(session) = existing {
        let issuer = live_issuer(db, &session, true).await?;
        let prior = broker_record(db, &session, issuer.generation).await?;
        let prior_binding: BrokerBinding = stored(prior.attestation)?;
        // A changed grant or requested roles fence outstanding tickets. The
        // same canonical conversation may enroll again against its original root.
        if prior.machine_id != machine || !same_native_scope(&prior_binding, binding) {
            return Err(Error::Unauthorized);
        }
        let generation = issuer.generation.checked_add(1).ok_or(Error::Conflict)?;
        sqlx::query!(
            "UPDATE checklist.issuer_bindings SET generation=$2 WHERE id=$1",
            &session,
            generation,
        )
        .execute(&mut *db)
        .await?;
        sqlx::query!(
            "UPDATE checklist.sessions SET authorization_generation=$2,revision=revision+1,last_seen=clock_timestamp()
             WHERE id=$1",
            &session, generation,
        ).execute(&mut *db).await?;
        sqlx::query!(
            "UPDATE checklist.identity_token_families SET revoked_at=clock_timestamp()
             WHERE issuer_id=$1 AND revoked_at IS NULL",
            &session,
        )
        .execute(&mut *db)
        .await?;
        let change = crate::triages::SessionAuthorityChange::Reenrolled {
            prior_generation: issuer.generation,
            new_generation: generation,
            preserve_binding: prior_binding == *binding && binding.roles.contains("orchestrator")
                && prior.workspace_revision == workspace.workspace_revision
                && prior.machine_grant_generation == workspace.machine_grant_generation,
        };
        (session, generation, Some(change))
    } else {
        let id = Uuid::new_v4().to_string();
        insert_issuer(db, &id, &id, Audience::Agent, None).await?;
        sqlx::query!(
            "INSERT INTO checklist.sessions
             (id,revision,principal,machine_id,parent_session_id,provider,native_installation,
              native_conversation_id,native_subagent_id,authorization_generation,state,last_seen)
             VALUES ($1,1,$1,$2,$3,$4,$5,$6,$7,1,'active',clock_timestamp())",
            &id,
            machine,
            binding.parent_session.as_deref(),
            &binding.provider,
            &binding.native_installation,
            &binding.conversation,
            binding.subagent.as_deref(),
        )
        .execute(&mut *db)
        .await?;
        sqlx::query!(
            "INSERT INTO checklist.native_conversations
             (issuer_lineage_id,provider,native_conversation_id,native_subagent_id,session_id)
             VALUES ($1,$2,$3,$4,$5)",
            machine,
            &binding.provider,
            &native_key,
            binding.subagent.as_deref(),
            &id,
        )
        .execute(&mut *db)
        .await?;
        (id, 1, None)
    };
    let allowed: BTreeSet<String> = stored(workspace.capabilities.clone())?;
    let effective: BTreeSet<&String> = allowed.intersection(&binding.capabilities).collect();
    let project = &workspace.project_id;
    sqlx::query!(
        "INSERT INTO checklist.identity_broker_sessions
         (session_id,machine_generation,workspace_id,workspace_revision,machine_grant_generation,attestation)
         VALUES ($1,$2,$3,$4,$5,$6) ON CONFLICT(session_id) DO UPDATE
          SET machine_generation=excluded.machine_generation, workspace_revision=excluded.workspace_revision,
              machine_grant_generation=excluded.machine_grant_generation, attestation=excluded.attestation",
        &session, machine_generation, &binding.workspace_id, workspace.workspace_revision,
        workspace.machine_grant_generation, json(binding)?,
    ).execute(&mut *db).await?;
    // A native re-enrollment cannot reinstate a signed project-grant revocation
    // or replace an existing grant with one carrying extra capabilities.
    let affected = sqlx::query!(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities)
         VALUES ($1,$2,1,$3,$4) ON CONFLICT (project_id,issuer_id) DO UPDATE
           SET generation=checklist.project_grants.generation+1,
               capabilities=(SELECT COALESCE(jsonb_agg(x), '[]'::jsonb)
                 FROM jsonb_array_elements_text(excluded.capabilities) AS t(x)
                 WHERE checklist.project_grants.capabilities ? x)
           WHERE checklist.project_grants.revoked_at IS NULL AND checklist.project_grants.workspace_id=$3",
        project, &session, &binding.workspace_id, json(&effective)?,
    ).execute(&mut *db).await?.rows_affected();
    if affected != 1 {
        return Err(Error::Unauthorized);
    }
    sqlx::query!(
        "INSERT INTO checklist.session_projects(project_id,session_id,workspace_id,generation,status,inbox_ordinal)
         VALUES ($1,$2,$3,1,'active',0) ON CONFLICT(project_id,session_id) DO UPDATE
            SET generation=checklist.session_projects.generation+1, status='active'",
        project, &session, &binding.workspace_id,
    ).execute(db).await?;
    Ok((session, generation, change))
}

fn same_native_scope(prior: &BrokerBinding, current: &BrokerBinding) -> bool {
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

fn native_key(binding: &BrokerBinding) -> Result<String, Error> {
    Ok(Digest::canonical(&[&binding.native_installation, &binding.conversation])?.to_string())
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

pub(super) async fn verify_broker_session(
    db: &mut PgConnection,
    session: &str,
    generation: i64,
    expected_machine: Option<&str>,
) -> Result<BrokerBinding, Error> {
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

pub(super) fn workspace_permits(permission: &str, required: Permission) -> bool {
    permission == "write" || (permission == "read" && required == Permission::Read)
}
