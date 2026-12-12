use super::{finish_broker_host, machine_identity};
use crate::{AuthError, Challenge, IdentityService, Subject};
use checklist_domain::identity::{Audience, BrokerBinding, MachineHost, PROJECT_SETUP};
use checklist_store_core::{Error, Lane};
use checklist_store_events::finish_transaction;
use checklist_store_identity::broker::{
    MachineProof, SetupChallenge, SetupFinish, machine_workspace, setup_spec,
};
use checklist_store_identity::challenges::consume;
use checklist_store_project_service::projects::{self, Effects, ProjectHooks};
use checklist_store_projects::{Actor, Fault};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

async fn bind_setup_project(
    db: &mut PgConnection,
    machine: &Subject,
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
    let (session, generation, _) = super::bind_session(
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
        host: Option<&MachineHost>,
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
        finish_broker_host(&mut db, &machine, host).await?;
        finish_transaction(db, events, false).await?;
        Ok(json!({"project":project,"credentials":credentials}))
    }

    async fn verify_setup(
        &self,
        db: &mut PgConnection,
        machine: &Subject,
        request: &SetupFinish,
    ) -> Result<Uuid, Error> {
        sqlx::query("SELECT checklist.lock_container_project_grants()")
            .execute(&mut *db)
            .await?;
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
}
