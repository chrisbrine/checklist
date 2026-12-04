mod conversation_proof;
mod session;
use conversation_proof::{admit_report, lock_reported_uuid, record_location};
use session::bind_session;

use super::{AuthError, Challenge, Credentials, IdentityService};
use checklist_domain::identity::{
    Audience, BrokerBinding, ConversationProofTarget, Digest, PROJECT_SETUP, decode_secret,
};
use checklist_store_core::{Error, Lane, mark_semantic};
use checklist_store_events::{EventDraft, finish_transaction};
pub use checklist_store_identity::broker::{AgentEnroll, SetupChallenge, SetupFinish};
use checklist_store_identity::broker::{
    MachineIdentity, MachineProof, Workspace, agent_spec, enrollment_target, machine_workspace,
    native_key, prior_broker_binding, same_native_scope, setup_spec, verify_parent,
};
use checklist_store_identity::challenges::consume;
use checklist_store_identity::pairing::{insert_issuer, live_issuer};
use checklist_store_identity::{json, now, stored};
use checklist_store_project_service::projects::{self as projects, Effects, ProjectHooks};
use checklist_store_projects::{Actor, Fault};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

fn machine_identity(subject: &super::Subject) -> MachineIdentity<'_> {
    MachineIdentity {
        id: subject.issuer_id(),
        generation: subject.generation(),
        epoch: subject.authority_epoch(),
    }
}

async fn bind_setup_project(
    db: &mut PgConnection,
    machine: &super::Subject,
    binding: &BrokerBinding,
    project: &Value,
) -> Result<(String, i64), Error> {
    let project_id = project["id"].as_str().ok_or(Error::Conflict)?;
    checklist_store_identity::broker::grant_setup_project(
        db,
        machine.issuer_id(),
        binding,
        project_id,
    )
    .await?;
    let workspace = machine_workspace(db, machine.issuer_id(), binding).await?;
    let (session, generation, _) = bind_session(
        db,
        machine.issuer_id(),
        machine.generation(),
        binding,
        &workspace,
        None,
    )
    .await?;
    Ok((session, generation))
}

impl IdentityService {
    pub async fn project_setup_challenge(
        &self,
        access: &str,
        request: SetupChallenge,
    ) -> Result<Challenge, AuthError> {
        let (mut db, state) = self.primary.begin(Lane::Write).await?;
        let machine = self
            .check_access(&mut db, access, Audience::Machine, state.authority_epoch)
            .await?;
        let spec = setup_spec(
            &mut db,
            machine_identity(&machine),
            &request.setup,
            request.arguments.as_ref(),
        )
        .await?;
        let challenge = self.credentials.new_challenge(&mut db, spec).await?;
        db.commit().await?;
        Ok(challenge)
    }

    pub async fn finish_project_setup(
        &self,
        access: &str,
        request: SetupFinish,
        hooks: &dyn ProjectHooks,
    ) -> Result<Value, AuthError> {
        let (mut db, state) = self.primary.begin(Lane::Write).await?;
        let epoch = state.authority_epoch;
        let machine = self
            .check_access(&mut db, access, Audience::Machine, epoch)
            .await?;
        let command = self.verify_setup(&mut db, &machine, &request).await?;
        let mut binding = request.setup.binding;
        binding.roles.retain(|role| role == "worker");
        let mut arguments = request.arguments;
        let fields = arguments.as_object_mut().ok_or(Error::InvalidInput)?;
        fields.remove("root_path");
        fields.remove("command_id");
        let actor = Actor {
            principal: machine.principal().to_owned(),
            issuer: machine.issuer_id().to_owned(),
            generation: machine.generation(),
            key_version: self.key_version,
            proof: None,
            command_id: command.to_string(),
        };
        let mut events = Vec::new();
        let project = projects::create(
            &mut db,
            &arguments,
            &mut Effects {
                actor: &actor,
                events: &mut events,
                origin: None,
                hooks,
            },
        )
        .await
        .map_err(|error| match error {
            Fault::Store(error) => error,
            Fault::Rule(_, _) => Error::InvalidInput,
        })?;
        let (session, generation) =
            bind_setup_project(&mut db, &machine, &binding, &project).await?;
        for event in &mut events {
            event.actor = session.clone();
        }
        let credentials = self
            .credentials
            .issue_family(&mut db, epoch, Audience::Agent, &session, generation)
            .await?;
        mark_semantic(&mut db).await?;
        finish_transaction(db, events, false).await?;
        Ok(json!({"project":project,"credentials":credentials}))
    }

    async fn verify_setup(
        &self,
        db: &mut PgConnection,
        machine: &super::Subject,
        request: &SetupFinish,
    ) -> Result<Uuid, Error> {
        // The machine row serializes two setup attempts before either can
        // claim an unused workspace. Ordinary enrollments use existing grants.
        let _: String = sqlx::query_scalar(
            "SELECT issuer_id::text FROM checklist.identity_machines WHERE issuer_id=$1 FOR UPDATE",
        )
        .bind(machine.issuer_id())
        .fetch_one(&mut *db)
        .await?;
        let epoch = machine.authority_epoch();
        let spec = setup_spec(
            db,
            machine_identity(machine),
            &request.setup,
            Some(&request.arguments),
        )
        .await?;
        let command = spec.command_id.ok_or(Error::InvalidInput)?;
        self.credentials
            .verify_machine_challenge(
                db,
                machine_identity(machine),
                &spec,
                MachineProof {
                    epoch,
                    challenge: request.challenge_id,
                    command,
                    signature: &request.signature,
                },
            )
            .await?;
        let replay: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.auth_challenges c
             JOIN checklist.identity_challenge_bindings b ON b.challenge_id=c.id
             WHERE c.issuer_id=$1 AND c.purpose=$2 AND b.command_id=$3 AND c.used_at IS NOT NULL)",
        )
        .bind(machine.issuer_id())
        .bind(PROJECT_SETUP)
        .bind(command)
        .fetch_one(&mut *db)
        .await?;
        if replay {
            return Err(Error::Unauthorized);
        }
        consume(db, request.challenge_id).await?;

        Ok(command)
    }

    pub async fn agent_challenge(
        &self,
        machine_access: &str,
        binding: &BrokerBinding,
    ) -> Result<Challenge, AuthError> {
        self.issue_agent_challenge(machine_access, binding, None)
            .await
            .map(|(challenge, _)| challenge)
    }

    pub async fn conversation_proof_challenge(
        &self,
        machine_access: &str,
        binding: &BrokerBinding,
        candidate: &ConversationProofTarget,
        opening_key: &str,
    ) -> Result<Value, AuthError> {
        let key = decode_secret::<32>(opening_key).map_err(Error::from)?;
        let (challenge, sealed) = self
            .issue_agent_challenge(machine_access, binding, Some((candidate, key)))
            .await?;
        Ok(json!({"envelope": challenge.envelope, "sealed_challenge": sealed}))
    }

    async fn issue_agent_challenge(
        &self,
        machine_access: &str,
        binding: &BrokerBinding,
        proof: Option<(&ConversationProofTarget, [u8; 32])>,
    ) -> Result<(Challenge, Option<String>), AuthError> {
        binding.validate().map_err(Error::from)?;
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        let epoch = installation.authority_epoch;
        let machine = self
            .check_access(&mut tx, machine_access, Audience::Machine, epoch)
            .await?;
        let workspace = machine_workspace(&mut tx, machine.issuer_id(), binding).await?;
        let mut spec = agent_spec(
            machine.issuer_id(),
            machine.generation(),
            epoch,
            binding,
            &workspace,
            now(&mut tx).await?,
        )?;
        if let Some((candidate, _)) = proof {
            spec.digest = binding
                .conversation_proof_digest(spec.digest, candidate)
                .map_err(Error::from)?;
        }
        let mut challenge = self.credentials.new_challenge(&mut tx, spec).await?;
        let sealed = proof
            .map(|(_, key)| challenge.envelope.seal_conversation_proof(&key))
            .transpose()
            .map_err(Error::from)?;
        tx.commit().await?;
        Ok((challenge, sealed))
    }

    pub async fn enroll_agent(
        &self,
        machine_access: &str,
        request: AgentEnroll,
    ) -> Result<Credentials, AuthError> {
        self.enroll_agent_with_proof(machine_access, request, None)
            .await
    }

    pub async fn enroll_agent_with_proof(
        &self,
        machine_access: &str,
        request: AgentEnroll,
        candidate: Option<&ConversationProofTarget>,
    ) -> Result<Credentials, AuthError> {
        request.binding.validate().map_err(Error::from)?;
        let principal = self.authenticate(machine_access, Audience::Machine).await?;
        let enroll =
            || self.enroll_agent_once(machine_access, &request, principal.issuer_id(), candidate);
        match enroll().await {
            Err(AuthError::Store(error)) if error.sqlstate() == Some("40001") => enroll().await,
            result => result,
        }
    }

    async fn enroll_agent_once(
        &self,
        machine_access: &str,
        request: &AgentEnroll,
        machine_id: &str,
        proof: Option<&ConversationProofTarget>,
    ) -> Result<Credentials, AuthError> {
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        let epoch = installation.authority_epoch;
        let binding = &request.binding;
        lock_reported_uuid(&mut tx, proof).await?;
        let discovery = discover_enrollment(&mut tx, machine_id, binding).await?;
        let (machine, workspace) = self
            .enrollment_scope(
                &mut tx,
                (machine_access, machine_id, epoch),
                binding,
                &discovery.project,
            )
            .await?;
        self.verify_enrollment(&mut tx, &machine, request, &workspace, proof)
            .await?;
        if let Some(collision) = admit_report(
            &mut tx,
            proof,
            (machine_id, &workspace.project_id, binding),
            discovery.discovered.as_deref(),
        )
        .await?
        {
            mark_semantic(&mut tx).await?;
            finish_transaction(tx, vec![collision], false).await?;
            return Err(Error::Unauthorized.into());
        }
        self.finish_agent_enrollment(
            tx,
            discovery,
            VerifiedEnrollment {
                machine: &machine,
                binding,
                workspace: &workspace,
                proof,
            },
        )
        .await
    }

    async fn finish_agent_enrollment(
        &self,
        mut tx: sqlx::Transaction<'static, sqlx::Postgres>,
        discovery: EnrollmentDiscovery,
        VerifiedEnrollment {
            machine,
            binding,
            workspace,
            proof,
        }: VerifiedEnrollment<'_>,
    ) -> Result<Credentials, AuthError> {
        let (session, generation, authority_change) = bind_session(
            &mut tx,
            machine.issuer_id(),
            machine.generation(),
            binding,
            workspace,
            discovery.discovered.as_deref(),
        )
        .await?;
        if let Some(proof) = proof {
            record_location(
                &mut tx,
                &session,
                proof,
                binding,
                (self.origin.as_str(), machine.issuer_id()),
            )
            .await?;
        }
        let credentials = self
            .credentials
            .issue_family(
                &mut tx,
                machine.authority_epoch(),
                Audience::Agent,
                &session,
                generation,
            )
            .await?;
        let events = reconcile_enrollment(
            &mut tx,
            discovery.fences,
            authority_change,
            machine.principal(),
            (&session, generation),
        )
        .await?;
        mark_semantic(&mut tx).await?;
        finish_transaction(tx, events, false).await?;
        Ok(credentials)
    }

    async fn enrollment_scope(
        &self,
        db: &mut PgConnection,
        (access, machine_id, epoch): (&str, &str, i64),
        binding: &BrokerBinding,
        project: &str,
    ) -> Result<(super::Subject, Workspace), AuthError> {
        let machine = self
            .check_access(db, access, Audience::Machine, epoch)
            .await?;
        if machine.issuer_id() != machine_id {
            return Err(Error::Unauthorized.into());
        }
        let workspace = machine_workspace(db, machine_id, binding).await?;
        if workspace.project_id != project {
            return Err(checklist_store_triage::retry_discovery(db).await.into());
        }
        Ok((machine, workspace))
    }
    async fn verify_enrollment(
        &self,
        db: &mut PgConnection,
        machine: &super::Subject,
        request: &AgentEnroll,
        workspace: &Workspace,
        candidate: Option<&ConversationProofTarget>,
    ) -> Result<(), Error> {
        let binding = &request.binding;
        let epoch = machine.authority_epoch();
        let mut spec = agent_spec(
            machine.issuer_id(),
            machine.generation(),
            epoch,
            binding,
            workspace,
            now(db).await?,
        )?;
        if let Some(candidate) = candidate {
            spec.digest = binding
                .conversation_proof_digest(spec.digest, candidate)
                .map_err(Error::from)?;
        }
        self.credentials
            .verify_machine_challenge(
                db,
                machine_identity(machine),
                &spec,
                MachineProof {
                    epoch,
                    challenge: request.challenge_id,
                    command: request.command_id,
                    signature: &request.signature,
                },
            )
            .await?;
        verify_parent(db, machine.issuer_id(), binding).await?;
        consume(db, request.challenge_id).await?;
        Ok(())
    }
}

struct VerifiedEnrollment<'a> {
    machine: &'a super::Subject,
    binding: &'a BrokerBinding,
    workspace: &'a Workspace,
    proof: Option<&'a ConversationProofTarget>,
}

struct EnrollmentDiscovery {
    project: String,
    discovered: Option<String>,
    fences: Option<checklist_store_triage::SessionWorkFences>,
}

async fn discover_enrollment(
    db: &mut PgConnection,
    machine: &str,
    binding: &BrokerBinding,
) -> Result<EnrollmentDiscovery, Error> {
    let (project, discovered) = enrollment_target(db, machine, binding).await?;
    let fences = if let Some(session) = discovered.as_deref() {
        Some(checklist_store_triage::lock_session_work(db, session, Some(&project)).await?)
    } else {
        None
    };
    Ok(EnrollmentDiscovery {
        project,
        discovered,
        fences,
    })
}

async fn reconcile_enrollment(
    db: &mut PgConnection,
    fences: Option<checklist_store_triage::SessionWorkFences>,
    authority_change: Option<checklist_store_triage::SessionAuthorityChange>,
    principal: &str,
    session: (&str, i64),
) -> Result<Vec<EventDraft>, Error> {
    match (fences, authority_change) {
        (Some(fences), Some(change)) => {
            checklist_store_triage::reconcile_session_authority(
                db,
                &fences,
                checklist_store_triage::WorkAttribution {
                    principal,
                    session: Some(session),
                    owner_proof: None,
                },
                change,
            )
            .await
        }
        (None, None) => Ok(Vec::new()),
        _ => Err(Error::Conflict),
    }
}
