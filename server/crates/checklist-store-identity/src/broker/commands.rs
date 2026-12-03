use super::{Workspace, native_key};
use crate::challenges::{AGENT_ENROLL, ChallengeSpec};
use crate::pairing::current_key;
use crate::{CredentialsStore, now};
use checklist_domain::identity::{
    Audience, BrokerBinding, Digest, KeyPurpose, PROJECT_SETUP, PROJECT_SETUP_METHOD, Signature,
    WorkspaceSetup,
};
use checklist_store_core::Error;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

#[derive(Clone, Copy)]
pub struct MachineIdentity<'a> {
    pub id: &'a str,
    pub generation: i64,
    pub epoch: i64,
}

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

pub struct MachineProof<'a> {
    pub epoch: i64,
    pub challenge: Uuid,
    pub command: Uuid,
    pub signature: &'a Signature,
}

impl CredentialsStore {
    pub async fn verify_machine_challenge(
        &self,
        db: &mut PgConnection,
        machine: MachineIdentity<'_>,
        spec: &ChallengeSpec<'_>,
        proof: MachineProof<'_>,
    ) -> Result<(), Error> {
        let row = self
            .challenge_row(db, proof.challenge, proof.epoch, Some(machine.id))
            .await?;
        let envelope = self.bound_envelope(&row, proof.challenge, spec, proof.command)?;
        current_key(
            db,
            machine.id,
            machine.generation,
            KeyPurpose::MachineAttestation,
        )
        .await?
        .verify(&envelope, proof.signature)
        .map_err(|_| Error::Unauthorized)
    }
}

pub async fn setup_spec<'a>(
    db: &mut PgConnection,
    machine: MachineIdentity<'a>,
    setup: &WorkspaceSetup,
    arguments: Option<&Value>,
) -> Result<ChallengeSpec<'a>, Error> {
    setup.validate()?;
    let binding = &setup.binding;
    let command_id = setup_command(setup, arguments)?;
    let free: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.identity_machines WHERE issuer_id=$1 AND providers ? $2)
         AND NOT EXISTS(SELECT FROM checklist.workspace_grants
             WHERE id=$3 OR (machine_id=$1 AND (root_ref=$4 OR root_fingerprint=$5)))
         AND NOT EXISTS(SELECT FROM checklist.native_conversations
             WHERE provider=$2 AND native_conversation_id=$6 AND native_subagent_id IS NULL)",
    ).bind(machine.id).bind(&binding.provider).bind(&binding.workspace_id).bind(&binding.root_ref)
        .bind(binding.root_fingerprint.as_bytes()).bind(native_key(binding)?).fetch_one(&mut *db).await?;
    if !free {
        return Err(Error::Unauthorized);
    }
    Ok(ChallengeSpec {
        epoch: machine.epoch,
        issuer_id: machine.id,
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

pub fn agent_spec<'a>(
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

fn setup_command(setup: &WorkspaceSetup, arguments: Option<&Value>) -> Result<Option<Uuid>, Error> {
    arguments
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
        .transpose()
}
