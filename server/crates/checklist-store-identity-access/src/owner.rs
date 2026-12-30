mod access;
mod admission;
mod agent;
mod enrollment;
mod grants;
mod host;
mod policy;
mod workspace;
pub use access::{check_agent_project, check_verified_agent_project};
#[cfg(test)]
use access::designated_action_capability;
pub use access::{agent_scope, project_generation, snapshot_owner_grant_generation};

use super::pairing::{live_issuer, revoke_keys_and_families};
use super::{ApprovedEnrollment, AuthError, Challenge, IdentityService, Subject};
#[cfg(test)]
use checklist_domain::identity::Permission;
use checklist_domain::identity::{
    Audience, Digest, EnrollmentPurpose, EnrollmentTarget, MachineApproval,
};
use checklist_store_admission::Operation;
use checklist_store_admission::authority::CommandScope;
use checklist_store_admission::{
    Access, Admission, Authorize, Caller, Command, CommandDigest, CommandId, CommandOutcome,
    Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Scope, Terminal, TransactionWork,
};
use checklist_store_core::{Error, Lane, check_identity};
use checklist_store_triage as triages;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

pub use checklist_store_identity::owner::{
    CommandFuture, OwnerCommand, OwnerHeaders, VerifiedOwner,
};
use checklist_store_identity::owner::{OwnerAttempt, OwnerExecution, OwnerPreparation};

pub use crate::assembly::AgentAction;
pub use crate::assembly::AgentScope;

/// Preparation hook implemented by `checklist-store-identity-service` workflow plans (CL-1016).
pub trait WorkflowPrepare: Send + Sync {
    fn check_role<'a>(&'a self, db: &'a mut PgConnection, role: &'a str) -> futures_util::future::BoxFuture<'a, Result<(), Error>>;
    fn prepare<'a>(&'a self, db: &'a mut PgConnection) -> futures_util::future::BoxFuture<'a, Result<(), Error>>;
}

pub struct AgentCommand<'a> {
    pub project: &'a str,
    pub action: AgentAction,
    pub mutation: Mutation<'a>,
    pub args: &'a Value,
}

#[derive(Clone, Copy)]
enum Authority<'a> {
    Owner {
        attempt: Option<&'a OwnerAttempt<'a>>,
        receipt: Option<CommandId>,
    },
    Agent(Option<AgentAction>),
}

struct Policy<'a> {
    service: &'a IdentityService,
    access: &'a str,
    authority: Authority<'a>,
    preparation: Option<Preparation<'a>>,
}

#[derive(Clone, Copy)]
pub enum Preparation<'a> {
    ContainerProjectGrants,
    MachineGrants(&'a str),
    ProjectWork(&'a str),
    Workflow(&'a dyn WorkflowPrepare),
    RevokeIssuer(&'a str, &'a Mutex<Option<triages::SessionWorkFences>>),
}

fn project_write_preparation<'a>(
    method: &str,
    project: Option<&'a str>,
    prepare_work: bool,
) -> Result<Option<Preparation<'a>>, Error> {
    match method {
        "project_create" => Ok(Some(Preparation::ContainerProjectGrants)),
        _ if prepare_work => Ok(Some(Preparation::ProjectWork(
            project.ok_or(Error::InvalidInput)?,
        ))),
        _ => Ok(None),
    }
}

impl IdentityService {
    pub async fn owner_challenge(
        &self, access: &str, method: &str, project: Option<&str>, command: Uuid, digest: Digest,
    ) -> Result<Challenge, AuthError> {
        self.credentials
            .owner_challenge(access, checklist_store_identity::owner::OwnerChallenge { method, project, command, digest })
            .await
    }
    pub async fn submit_owner<F>(&self, access: &str, command: OwnerCommand<'_>, apply: F) -> Result<Receipt, AuthError>
    where
        F: for<'db> FnMut(&'db mut PgConnection, VerifiedOwner) -> CommandFuture<'db> + Send,
    {
        self.submit_owner_with_preparation(access, command, None, apply).await
    }

    pub fn submit_owner_with_work_fence<'a, F>(
        &'a self, access: &'a str, command: OwnerCommand<'a>, prepare_work: bool, apply: F,
    ) -> futures_util::future::BoxFuture<'a, Result<Receipt, AuthError>>
    where
        F: for<'db> FnMut(&'db mut PgConnection, VerifiedOwner) -> CommandFuture<'db> + Send + 'static,
    {
        let preparation = project_write_preparation(command.method, command.project, prepare_work);
        Box::pin(async move { self.submit_owner_with_preparation(access, command, preparation?, apply).await })
    }

    pub async fn submit_owner_with_preparation<F>(
        &self, access: &str, command: OwnerCommand<'_>, preparation: Option<Preparation<'_>>, apply: F,
    ) -> Result<Receipt, AuthError>
    where
        F: for<'db> FnMut(&'db mut PgConnection, VerifiedOwner) -> CommandFuture<'db> + Send,
    {
        let hooks = OwnerHooks { service: self, preparation };
        let exec = OwnerExecution { admission: &self.admission, access, command: &command, preparation: &hooks };
        self.credentials.submit_owner(exec, apply).await
    }
    pub async fn owner_receipt(&self, access: &str, project: Option<&str>, id: &str) -> Result<Receipt, Error> {
        let command_id = id.parse()?;
        let result = async {
            let (subject, scope) = self.subject_scope(access, Audience::Owner, project).await?;
            let authority = Authority::Owner { attempt: None, receipt: Some(command_id) };
            let policy = Policy { service: self, access, authority, preparation: None };
            self.admission.command_status(subject.caller(), scope, id, &policy).await
        }
        .await;
        match result {
            Ok(receipt) => Ok(receipt),
            Err(error) => Err(self.owner_recovery_error(access, command_id, project, None, error.into()).await.into()),
        }
    }

    pub async fn operation_receipt(
        &self, access: &str, subject: &Subject, scope: Scope<'_>,
        operation: Uuid, (command, action): (&str, AgentAction),
    ) -> Result<Operation, Error> {
        let authority = match subject.audience() {
            Audience::Owner => Authority::Owner { attempt: None, receipt: Some(command.parse()?) },
            Audience::Agent => Authority::Agent(Some(action)),
            Audience::Machine | Audience::Browser => return Err(Error::Unauthorized),
        };
        let policy = Policy { service: self, access, authority, preparation: None };
        self.admission.operation_get(subject.caller(), scope, operation, &policy).await
    }

    pub async fn owner_recovery_error(
        &self, access: &str, id: CommandId, project: Option<&str>,
        intent: Option<(&str, &CommandDigest)>, error: AuthError,
    ) -> AuthError {
        self.credentials.owner_recovery_error(access, id, project, intent, error).await
    }
    async fn admit_owner(
        &self, db: &mut PgConnection, subject: &Subject, attempt: &OwnerAttempt<'_>, grant_generation: Option<i64>,
    ) -> Result<(), Error> {
        self.credentials.admit_owner(db, &credential_identity(subject), attempt, grant_generation).await
    }
    pub async fn check_original_device(&self, db: &mut PgConnection, subject: &Subject, id: CommandId) -> Result<(), Error> {
        self.credentials.check_original_device(db, &credential_identity(subject), id).await
    }

    pub async fn can_reconcile_stalled_upload(
        &self, db: &mut PgConnection, (access, project): (&str, &str),
        (method, args, mutation): (&str, &Value, Mutation<'_>), (owner, grant_generation): (bool, i64),
    ) -> Result<bool, AuthError> {
        let Some((cmd_id, digest, attempt)) = parse_stalled_intent(project, (method, args, mutation), owner) else { return Ok(false); };
        let audience = if owner { Audience::Owner } else { Audience::Agent };
        let subject = self.authenticate_on(db, access, audience).await?;
        let cred = credential_identity(&subject);
        let existing = self.reconcilable_command_row(db, (&cred.principal, &cmd_id.to_string()), (method, project, digest.bytes())).await?;
        if existing == Some(false) { return Ok(false); }
        let check_proof = existing.is_none() || method != "attachment_add" || mutation.admission.is_some();
        if check_proof && self.admission.verify_caller_admission(subject.caller(), cmd_id, mutation.admission).is_err() { return Ok(false); }
        self.verify_stalled_owner(db, &cred, &attempt, owner, (existing.is_some(), grant_generation)).await
    }

    async fn reconcilable_command_row(
        &self, db: &mut PgConnection, (principal, command_id): (&str, &str), (method, project, digest): (&str, &str, &[u8]),
    ) -> Result<Option<bool>, Error> {
        Ok(sqlx::query_scalar(
            "SELECT COALESCE(c.method=$3 AND c.project_id=$4 AND c.digest::bytea=$5
                AND c.state='accepted' AND c.receipt_kind='command'
                AND NOT COALESCE(c.replay_until<=clock_timestamp() AND c.protected_refcount=0, false)
                AND NOT COALESCE(o.interruption_replay_until<=clock_timestamp(), false)
                AND o.state='failed' AND o.recoverable AND NOT o.outcome_unknown AND o.incarnation=$6, false)
             FROM checklist.commands c LEFT JOIN checklist.operations o ON o.principal=c.principal AND o.command_id=c.command_id
             WHERE c.principal=$1 AND c.command_id=$2",
        )
        .bind(principal).bind(command_id).bind(method).bind(project).bind(digest)
        .bind(self.admission.identity().incarnation).fetch_optional(db).await?)
    }

    async fn verify_stalled_owner(
        &self, db: &mut PgConnection, cred: &checklist_store_identity::CredentialIdentity,
        attempt: &OwnerAttempt<'_>, owner: bool, (replaying, grant_generation): (bool, i64),
    ) -> Result<bool, AuthError> {
        if !owner { return Ok(true); }
        if replaying && self.credentials.check_original_device(db, cred, attempt.id).await.is_err() { return Ok(false); }
        Ok(self.credentials.verify_owner_readonly(db, cred, attempt, Some(grant_generation)).await.is_ok())
    }
}

#[derive(Clone, Copy)]
pub struct Mutation<'a> {
    pub command_id: &'a str,
    pub admission: Option<&'a str>,
    pub signature: Option<&'a OwnerHeaders>,
}

impl<'a> Mutation<'a> {
    pub fn owner_command(&self, method: &'a str, args: &'a Value) -> OwnerCommand<'a> {
        OwnerCommand {
            method, project: None, command_id: self.command_id, admission: self.admission,
            signature: self.signature, args, legacy_digest: None,
            removal_scope: RemovalScope::Store, removes_content: false,
        }
    }

    pub fn project_owner_command(&self, project: &'a str, method: &'a str, args: &'a Value) -> OwnerCommand<'a> {
        let mut cmd = self.owner_command(method, args);
        (cmd.project, cmd.removal_scope) = (Some(project), RemovalScope::Project);
        cmd
    }
}

fn success(data: Value) -> TransactionWork<CommandOutcome> {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(data),
    )))
}

use checklist_store_identity::owner::validate_args;

fn parse_stalled_intent<'a>(
    project: &'a str, (method, args, mutation): (&'a str, &'a Value, Mutation<'a>), owner: bool,
) -> Option<(CommandId, CommandDigest, OwnerAttempt<'a>)> {
    validate_args(args).ok()?;
    if !owner && mutation.signature.is_some() { return None; }
    let id = mutation.command_id.parse::<CommandId>().ok()?;
    let digest = CommandDigest::from_normalized(method, Some(project), args).ok()?;
    let raw = Digest::from_slice(digest.bytes()).ok()?;
    Some((id, digest, OwnerAttempt { method, project: Some(project), id, digest: raw, signature: mutation.signature, args }))
}

pub fn credential_identity(subject: &Subject) -> checklist_store_identity::CredentialIdentity {
    checklist_store_identity::CredentialIdentity {
        audience: subject.audience(),
        id: subject.issuer_id().to_owned(),
        principal: subject.principal().to_owned(),
        generation: subject.generation(),
        epoch: subject.authority_epoch(),
    }
}

struct OwnerHooks<'a> {
    service: &'a IdentityService,
    preparation: Option<Preparation<'a>>,
}
#[cfg(test)]
mod designated_ack_tests {
    use super::*;

    #[test]
    fn designated_ack_requires_the_exact_worker_action_and_inbox_capability() {
        let ack = AgentAction {
            method: "message_ack",
            capability: "message_ack",
            role: "worker",
            permission: Permission::Write,
        };
        for action in [
            AgentAction {
                role: "orchestrator",
                ..ack
            },
            AgentAction {
                capability: "session_inbox",
                ..ack
            },
            AgentAction {
                permission: Permission::Read,
                ..ack
            },
            AgentAction {
                method: "message_send",
                capability: "message_send",
                ..ack
            },
        ] {
            assert_eq!(designated_action_capability(action), None);
        }
        assert_eq!(designated_action_capability(ack), Some("session_inbox"));
    }

    #[test]
    fn project_owner_command_sets_project_and_project_removal_scope() {
        let args = json!({"k": "v"});
        let m = Mutation { command_id: "00000000-0000-0000-0000-000000000001", admission: None, signature: None };
        assert_eq!((m.owner_command("s", &args).project, m.owner_command("s", &args).removal_scope), (None, RemovalScope::Store));
        let p = m.project_owner_command("proj-1", "backup_export", &args);
        assert_eq!((p.project, p.removal_scope, p.method), (Some("proj-1"), RemovalScope::Project, "backup_export"));
    }
}
