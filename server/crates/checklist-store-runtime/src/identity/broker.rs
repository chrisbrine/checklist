mod session;
use session::bind_session;

use super::challenges::consume;
use super::pairing::{insert_issuer, live_issuer};
use super::{AuthError, Challenge, Credentials, IdentityService, json, now, stored};
use crate::base::{Error, Lane};
use checklist_domain::identity::{Audience, BrokerBinding, Digest, PROJECT_SETUP};
pub(super) use checklist_store_identity::broker::workspace_permits;
pub use checklist_store_identity::broker::{AgentEnroll, SetupChallenge, SetupFinish};
use checklist_store_identity::broker::{
    MachineIdentity, MachineProof, Workspace, agent_spec, enrollment_target, machine_workspace,
    native_key, prior_broker_binding, same_native_scope, setup_spec, verify_parent,
};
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
    ) -> Result<Value, AuthError> {
        let (mut db, state) = self.store.begin(Lane::Write).await?;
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
        let actor = crate::projects::Actor {
            principal: machine.principal().to_owned(),
            issuer: machine.issuer_id().to_owned(),
            generation: machine.generation(),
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
        checklist_store_identity::broker::grant_setup_project(
            &mut db,
            machine.issuer_id(),
            &binding,
            project_id,
        )
        .await?;
        let workspace = machine_workspace(&mut db, machine.issuer_id(), &binding).await?;
        let (session, generation, _) = bind_session(
            &mut db,
            machine.issuer_id(),
            machine.generation(),
            &binding,
            &workspace,
            None,
        )
        .await?;
        for event in &mut events {
            event.actor = session.clone();
        }
        let credentials = self
            .credentials
            .issue_family(&mut db, epoch, Audience::Agent, &session, generation)
            .await?;
        crate::base::mark_semantic(&mut db).await?;
        crate::events::finish_transaction(db, events, false).await?;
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
        binding.validate().map_err(Error::from)?;
        let (mut tx, installation) = self.store.begin(Lane::Write).await?;
        let epoch = installation.authority_epoch;
        let machine = self
            .check_access(&mut tx, machine_access, Audience::Machine, epoch)
            .await?;
        let workspace = machine_workspace(&mut tx, machine.issuer_id(), binding).await?;
        let spec = agent_spec(
            machine.issuer_id(),
            machine.generation(),
            epoch,
            binding,
            &workspace,
            now(&mut tx).await?,
        )?;
        let challenge = self.credentials.new_challenge(&mut tx, spec).await?;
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
        match self
            .enroll_agent_once(machine_access, &request, principal.issuer_id())
            .await
        {
            Err(AuthError::Store(error)) if error.sqlstate() == Some("40001") => {
                self.enroll_agent_once(machine_access, &request, principal.issuer_id())
                    .await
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
        let (enrollment_project, discovered) =
            enrollment_target(&mut tx, machine_id, binding).await?;
        let fences = if let Some(session) = discovered.as_deref() {
            Some(
                crate::triages::lock_session_work(&mut tx, session, Some(&enrollment_project))
                    .await?,
            )
        } else {
            None
        };
        let machine = self
            .check_access(&mut tx, machine_access, Audience::Machine, epoch)
            .await?;
        if machine.issuer_id() != machine_id {
            return Err(Error::Unauthorized.into());
        }
        let workspace = machine_workspace(&mut tx, machine.issuer_id(), binding).await?;
        if workspace.project_id != enrollment_project {
            return Err(crate::triages::retry_discovery(&mut tx).await.into());
        }
        self.verify_enrollment(&mut tx, &machine, request, &workspace)
            .await?;
        let (session, generation, authority_change) = bind_session(
            &mut tx,
            machine.issuer_id(),
            machine.generation(),
            binding,
            &workspace,
            discovered.as_deref(),
        )
        .await?;
        let credentials = self
            .credentials
            .issue_family(&mut tx, epoch, Audience::Agent, &session, generation)
            .await?;
        let events = reconcile_enrollment(
            &mut tx,
            fences,
            authority_change,
            machine.principal(),
            (&session, generation),
        )
        .await?;
        crate::base::mark_semantic(&mut tx).await?;
        crate::events::finish_transaction(tx, events, false).await?;
        Ok(credentials)
    }
    async fn verify_enrollment(
        &self,
        db: &mut PgConnection,
        machine: &super::Subject,
        request: &AgentEnroll,
        workspace: &Workspace,
    ) -> Result<(), Error> {
        let binding = &request.binding;
        let epoch = machine.authority_epoch();
        let spec = agent_spec(
            machine.issuer_id(),
            machine.generation(),
            epoch,
            binding,
            workspace,
            now(db).await?,
        )?;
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

async fn reconcile_enrollment(
    db: &mut PgConnection,
    fences: Option<crate::triages::SessionWorkFences>,
    authority_change: Option<crate::triages::SessionAuthorityChange>,
    principal: &str,
    session: (&str, i64),
) -> Result<Vec<crate::events::EventDraft>, Error> {
    match (fences, authority_change) {
        (Some(fences), Some(change)) => {
            crate::triages::reconcile_session_authority(
                db,
                &fences,
                crate::triages::WorkAttribution {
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
