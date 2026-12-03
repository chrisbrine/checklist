mod access;
mod agent;
mod enrollment;
mod policy;
pub(crate) use access::check_agent_project;
#[cfg(test)]
use access::designated_action_capability;
pub(super) use access::{agent_scope, project_generation};

#[path = "../owner_settings_slice/worker_read.rs"]
mod settings_read;

use super::pairing::{live_issuer, revoke_keys_and_families};
use super::{ApprovedEnrollment, AuthError, Challenge, IdentityService, Subject};
use crate::admission::{
    Access, Admission, Authorize, Caller, Command, CommandDigest, CommandId, CommandOutcome,
    CommandScope, Receipt, ReceiptBody, ReceiptOutcome, RemovalScope, Scope, Terminal,
    TransactionWork,
};
use crate::base::{Error, Lane, check_identity};
#[cfg(test)]
use checklist_domain::identity::Permission;
use checklist_domain::identity::{
    Audience, Digest, EnrollmentPurpose, EnrollmentTarget, MachineApproval,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

pub use checklist_store_identity::owner::{
    CommandFuture, OwnerCommand, OwnerHeaders, VerifiedOwner,
};
use checklist_store_identity::owner::{OwnerAttempt, OwnerExecution, OwnerPreparation};

pub use checklist_store_identity_service::assembly::AgentAction;
pub(super) use checklist_store_identity_service::assembly::AgentScope;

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
pub(super) enum Preparation<'a> {
    ProjectWork(&'a str),
    Workflow(&'a super::workflow::Preparation),
    RevokeIssuer(
        &'a str,
        &'a Mutex<Option<crate::triages::SessionWorkFences>>,
    ),
}

impl IdentityService {
    pub async fn mint(&self, access: &str, audience: Audience) -> Result<Admission, AuthError> {
        let subject = self.authenticate(access, audience).await?;
        let authority = match audience {
            Audience::Owner => Authority::Owner {
                attempt: None,
                receipt: None,
            },
            Audience::Agent => Authority::Agent(None),
            Audience::Machine => return Err(Error::Unauthorized.into()),
        };
        self.store
            .mint_command(
                subject.caller(),
                &Policy {
                    service: self,
                    access,
                    authority,
                    preparation: None,
                },
            )
            .await
            .map_err(AuthError::from)
    }

    pub async fn owner_challenge(
        &self,
        access: &str,
        method: &str,
        project: Option<&str>,
        command: Uuid,
        digest: Digest,
    ) -> Result<Challenge, AuthError> {
        self.credentials
            .owner_challenge(
                access,
                checklist_store_identity::owner::OwnerChallenge {
                    method,
                    project,
                    command,
                    digest,
                },
            )
            .await
    }
    pub async fn submit_owner<F>(
        &self,
        access: &str,
        command: OwnerCommand<'_>,
        apply: F,
    ) -> Result<Receipt, AuthError>
    where
        F: for<'db> FnMut(&'db mut PgConnection, VerifiedOwner) -> CommandFuture<'db> + Send,
    {
        self.submit_owner_with_preparation(access, command, None, apply)
            .await
    }

    pub(crate) async fn submit_owner_with_work_fence<F>(
        &self,
        access: &str,
        command: OwnerCommand<'_>,
        prepare_work: bool,
        apply: F,
    ) -> Result<Receipt, AuthError>
    where
        F: for<'db> FnMut(&'db mut PgConnection, VerifiedOwner) -> CommandFuture<'db> + Send,
    {
        let preparation = if prepare_work {
            Some(Preparation::ProjectWork(
                command.project.ok_or(Error::InvalidInput)?,
            ))
        } else {
            None
        };
        self.submit_owner_with_preparation(access, command, preparation, apply)
            .await
    }

    pub(super) async fn submit_owner_with_preparation<F>(
        &self,
        access: &str,
        command: OwnerCommand<'_>,
        preparation: Option<Preparation<'_>>,
        apply: F,
    ) -> Result<Receipt, AuthError>
    where
        F: for<'db> FnMut(&'db mut PgConnection, VerifiedOwner) -> CommandFuture<'db> + Send,
    {
        self.credentials
            .submit_owner(
                OwnerExecution {
                    admission: &self.store.admission,
                    access,
                    command: &command,
                    preparation: &OwnerHooks {
                        service: self,
                        preparation,
                    },
                },
                apply,
            )
            .await
    }
    pub async fn owner_receipt(
        &self,
        access: &str,
        project: Option<&str>,
        id: &str,
    ) -> Result<Receipt, Error> {
        let command_id = id.parse()?;
        let result = async {
            let (subject, scope) = self.subject_scope(access, Audience::Owner, project).await?;
            let policy = Policy {
                service: self,
                access,
                authority: Authority::Owner {
                    attempt: None,
                    receipt: Some(command_id),
                },
                preparation: None,
            };
            self.store
                .command_status(subject.caller(), scope, id, &policy)
                .await
        }
        .await;
        match result {
            Ok(receipt) => Ok(receipt),
            Err(error) => Err(self
                .owner_recovery_error(access, command_id, project, None, error.into())
                .await
                .into()),
        }
    }

    async fn owner_recovery_error(
        &self,
        access: &str,
        id: CommandId,
        project: Option<&str>,
        intent: Option<(&str, &CommandDigest)>,
        error: AuthError,
    ) -> AuthError {
        self.credentials
            .owner_recovery_error(access, id, project, intent, error)
            .await
    }
    async fn admit_owner(
        &self,
        db: &mut PgConnection,
        subject: &Subject,
        attempt: &OwnerAttempt<'_>,
        grant_generation: Option<i64>,
    ) -> Result<(), Error> {
        self.credentials
            .admit_owner(db, &credential_identity(subject), attempt, grant_generation)
            .await
    }
    pub(super) async fn check_original_device(
        &self,
        db: &mut PgConnection,
        subject: &Subject,
        id: CommandId,
    ) -> Result<(), Error> {
        self.credentials
            .check_original_device(db, &credential_identity(subject), id)
            .await
    }
}

pub struct Mutation<'a> {
    pub command_id: &'a str,
    pub admission: Option<&'a str>,
    pub signature: Option<&'a OwnerHeaders>,
}

impl<'a> Mutation<'a> {
    fn owner_command(&self, method: &'a str, args: &'a Value) -> OwnerCommand<'a> {
        OwnerCommand {
            method,
            project: None,
            command_id: self.command_id,
            admission: self.admission,
            signature: self.signature,
            args,
            legacy_digest: None,
            removal_scope: RemovalScope::Store,
            removes_content: false,
        }
    }
}

fn success(data: Value) -> TransactionWork<CommandOutcome> {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(data),
    )))
}

use checklist_store_identity::owner::validate_args;

#[path = "../projects/access/mod.rs"]
mod projects_access;

pub(super) fn credential_identity(
    subject: &Subject,
) -> checklist_store_identity::CredentialIdentity {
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
}
