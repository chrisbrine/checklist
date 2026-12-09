mod conversation_proof;
mod session;
mod setup;
use conversation_proof::{admit_report, lock_reported_uuid, record_location};
use session::bind_session;

use super::{AuthError, Challenge, Credentials, IdentityService};
use checklist_domain::identity::{
    Audience, BrokerBinding, ConversationProofTarget, Digest, MachineHost, decode_secret,
};
use checklist_store_communication::messages::carry_generation;
use checklist_store_core::{Error, Lane, mark_semantic};
use checklist_store_events::{EventDraft, finish_transaction};
pub use checklist_store_identity::broker::{AgentEnroll, SetupChallenge, SetupFinish};
use checklist_store_identity::broker::{
    MachineIdentity, MachineProof, Workspace, agent_spec, enrollment_target, machine_workspace,
    native_key, prior_broker_binding, same_native_scope, verify_parent,
};
use checklist_store_identity::challenges::consume;
use checklist_store_identity::host_report::report_machine_host;
use checklist_store_identity::pairing::{insert_issuer, live_issuer};
use checklist_store_identity::{json, now};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

fn machine_identity(subject: &super::Subject) -> MachineIdentity<'_> {
    MachineIdentity {
        id: subject.issuer_id(),
        generation: subject.generation(),
        epoch: subject.authority_epoch(),
    }
}

impl IdentityService {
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
        self.enroll_agent_reporting(machine_access, request, candidate, None)
            .await
    }

    pub async fn enroll_agent_reporting(
        &self,
        machine_access: &str,
        request: AgentEnroll,
        candidate: Option<&ConversationProofTarget>,
        host: Option<&MachineHost>,
    ) -> Result<Credentials, AuthError> {
        request.binding.validate().map_err(Error::from)?;
        let principal = self.authenticate(machine_access, Audience::Machine).await?;
        let enroll = || {
            self.enroll_agent_once(
                machine_access,
                &request,
                principal.issuer_id(),
                candidate,
                host,
            )
        };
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
        host: Option<&MachineHost>,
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
                host,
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
            host,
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
        finish_broker_host(&mut tx, machine, host).await?;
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
    host: Option<&'a MachineHost>,
}

async fn finish_broker_host(
    db: &mut PgConnection,
    machine: &super::Subject,
    host: Option<&MachineHost>,
) -> Result<(), Error> {
    if let Some(host) = host {
        report_machine_host(db, machine.issuer_id(), machine.generation(), host).await?;
    }
    mark_semantic(db).await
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
            let rotated = matches!(
                change,
                checklist_store_triage::SessionAuthorityChange::Reenrolled { .. }
            );
            let mut events = checklist_store_triage::reconcile_session_authority(
                db,
                &fences,
                checklist_store_triage::WorkAttribution {
                    principal,
                    session: Some(session),
                    owner_proof: None,
                },
                change,
            )
            .await?;
            if rotated {
                // Same native conversation, new generation: queued notes follow it.
                let (id, generation) = session;
                events.extend(carry_generation(db, id, generation).await?);
            }
            Ok(events)
        }
        (None, None) => Ok(Vec::new()),
        _ => Err(Error::Conflict),
    }
}
