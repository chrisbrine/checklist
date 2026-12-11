mod challenge;
pub use challenge::OwnerChallenge;
mod policy;
mod proof;
pub(crate) use proof::lock_owner_intent;
mod recovery;

use crate::challenges::{ChallengeSpec, OWNER_COMMAND, consume, envelope_json};
use crate::pairing::{ApprovalOwner, current_key};
use crate::{AuthError, Challenge, CredentialIdentity, CredentialsStore, now};
use checklist_domain::identity::{Audience, Digest, KeyPurpose, Signature};
use checklist_store_admission::{
    Access, AdmissionStore, Authorize, Caller, Command, CommandDigest, CommandId, CommandOutcome,
    Receipt, RemovalScope, Scope, TransactionWork,
};
use checklist_store_core::{Error, Lane};
use serde::Deserialize;
use serde_json::Value;
use sqlx::PgConnection;
use std::{future::Future, pin::Pin};
use time::Duration;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OwnerHeaders {
    pub device_id: String,
    pub challenge_id: Uuid,
    pub signature: Signature,
}

/// Only the signed owner execution path can construct this handle. The
/// domain stores its ID with owner-origin records in the same transaction.
#[derive(Clone)]
pub struct VerifiedOwner {
    proof_id: Uuid,
    principal: String,
    device: Option<ApprovalOwner>,
}

impl VerifiedOwner {
    pub fn proof_id(&self) -> Uuid {
        self.proof_id
    }

    pub fn principal(&self) -> &str {
        &self.principal
    }

    pub fn into_approval_owner(self) -> Result<ApprovalOwner, Error> {
        self.device.ok_or(Error::Unauthorized)
    }

    pub(crate) fn browser(proof_id: Uuid, principal: String) -> Self {
        Self {
            proof_id,
            principal,
            device: None,
        }
    }
}

pub type CommandFuture<'db> =
    Pin<Box<dyn Future<Output = Result<TransactionWork<CommandOutcome>, Error>> + Send + 'db>>;

pub struct OwnerCommand<'a> {
    pub method: &'a str,
    pub project: Option<&'a str>,
    pub command_id: &'a str,
    pub admission: Option<&'a str>,
    pub signature: Option<&'a OwnerHeaders>,
    /// The path-normalized logical arguments from the typed application route.
    pub args: &'a Value,
    pub legacy_digest: Option<&'a str>,
    pub removal_scope: RemovalScope,
    pub removes_content: bool,
}

pub struct OwnerAttempt<'a> {
    pub method: &'a str,
    pub project: Option<&'a str>,
    pub id: CommandId,
    pub digest: Digest,
    pub signature: Option<&'a OwnerHeaders>,
    pub args: &'a Value,
}

pub struct OwnerExecution<'a, P> {
    pub admission: &'a AdmissionStore,
    pub access: &'a str,
    pub command: &'a OwnerCommand<'a>,
    pub preparation: &'a P,
}

pub trait OwnerPreparation: Sync {
    fn prepares_new(&self, attempt: &OwnerAttempt<'_>) -> bool;
    fn prepare_new(
        &self,
        db: &mut PgConnection,
        attempt: &OwnerAttempt<'_>,
    ) -> impl Future<Output = Result<(), Error>> + Send;
    fn reserved_command_id(
        &self,
        db: &mut PgConnection,
        attempt: &OwnerAttempt<'_>,
    ) -> impl Future<Output = Result<bool, Error>> + Send;
}

fn caller(subject: &CredentialIdentity) -> Result<Caller<'_>, Error> {
    let kind = subject.native_issuer_kind()?;
    Ok(Caller::Issuer {
        principal: &subject.principal,
        id: &subject.id,
        kind,
        generation: subject.generation,
        authority_epoch: subject.epoch,
    })
}

impl CredentialsStore {
    pub async fn submit_owner<P: OwnerPreparation, F>(
        &self,
        execution: OwnerExecution<'_, P>,
        apply: F,
    ) -> Result<Receipt, AuthError>
    where
        F: for<'db> FnMut(&'db mut PgConnection, VerifiedOwner) -> CommandFuture<'db> + Send,
    {
        let OwnerExecution {
            access, command, ..
        } = &execution;
        validate_args(command.args)?;
        let digest = CommandDigest::from_normalized(command.method, command.project, command.args)?;
        let attempt = OwnerAttempt {
            method: command.method,
            project: command.project,
            id: command.command_id.parse()?,
            digest: Digest::from_slice(digest.bytes()).map_err(Error::from)?,
            signature: command.signature,
            args: command.args,
        };
        let result = self
            .execute_owner(&execution, &attempt, digest, apply)
            .await;
        match result {
            Err(error)
                if !matches!(
                    error,
                    AuthError::Unauthenticated
                        | AuthError::Store(
                            Error::OwnerProofRefused
                                | Error::IdempotencyConflict
                                | Error::AdmissionRequired
                        )
                ) =>
            {
                Err(self
                    .owner_recovery_error(
                        access,
                        attempt.id,
                        command.project,
                        Some((command.method, &digest)),
                        error,
                    )
                    .await)
            }
            result => result,
        }
    }
    async fn execute_owner<P: OwnerPreparation, F>(
        &self,
        execution: &OwnerExecution<'_, P>,
        attempt: &OwnerAttempt<'_>,
        digest: CommandDigest,
        mut apply: F,
    ) -> Result<Receipt, AuthError>
    where
        F: for<'db> FnMut(&'db mut PgConnection, VerifiedOwner) -> CommandFuture<'db> + Send,
    {
        let OwnerExecution {
            admission,
            access,
            command,
            preparation,
        } = execution;
        let (subject, scope) = self.owner_scope(access, command.project).await?;
        let policy = policy::OwnerPolicy {
            service: self,
            access,
            attempt,
            preparation: *preparation,
        };
        let stored = Command {
            caller: caller(&subject)?,
            scope,
            method: command.method,
            wire_id: command.command_id,
            proof: command.admission,
            digest,
            legacy_digest: command.legacy_digest,
            removal_scope: command.removal_scope,
            removes_content: command.removes_content,
        };
        let verified = command.signature.map(|headers| VerifiedOwner {
            proof_id: headers.challenge_id,
            principal: subject.principal.to_owned(),
            device: Some(ApprovalOwner {
                issuer_id: subject.id.to_owned(),
                generation: subject.generation,
            }),
        });
        Ok(admission
            .submit(&stored, &policy, async move |db| {
                let proof = verified.clone().ok_or(Error::Unauthorized)?;
                apply(db, proof).await
            })
            .await?)
    }
}

pub fn validate_args(args: &Value) -> Result<(), Error> {
    let args = args.as_object().ok_or(Error::InvalidInput)?;
    if [
        "actor",
        "role",
        "origin",
        "human_origin",
        "owner_proof",
        "proof_id",
        "device_id",
    ]
    .iter()
    .any(|field| args.contains_key(*field))
    {
        return Err(Error::InvalidInput);
    }
    Ok(())
}
