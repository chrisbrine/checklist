//! Backup records and operator-worker boundaries. Object I/O belongs to 4B.

use super as records;
use records::{consent, owner_command, worker_command};

use checklist_store_backup_records::{
    attention, generations,
    validation::{id, validate},
};

use checklist_domain::{
    backup_records::Method,
    identity::{Audience, Permission, identifier_valid},
};
use checklist_store_admission::{Receipt, RemovalScope};
use checklist_store_core::{Error, Primary};
use checklist_store_identity::CredentialIdentity;
use checklist_store_identity_access::{
    AgentAction, AgentCommand, AuthError, IdentityService, Mutation, OwnerCommand,
};
use serde_json::Value;
use sqlx::PgConnection;
use std::sync::Arc;

#[derive(Clone)]
pub struct BackupRecords {
    primary: Arc<Primary>,
    identity: Arc<IdentityService>,
}

impl BackupRecords {
    pub fn new(primary: Arc<Primary>, identity: Arc<IdentityService>) -> Self {
        Self { primary, identity }
    }

    pub async fn dismiss_attention(
        &self,
        access: &str,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, AuthError> {
        let id = id(args, "failure_id")?;
        if args.as_object().is_none_or(|args| args.len() != 1) {
            return Err(Error::InvalidInput.into());
        }
        let failure = id.to_owned();
        dismiss_attention_inner(self, access, args, mutation, &failure).await
    }

    pub async fn storage_status(&self, access: &str) -> Result<Value, AuthError> {
        let snapshot = self.authenticate_owner(access).await?;
        let owner_device = snapshot.id.clone();
        records::owner_read(&self.primary, &snapshot, async move |db| {
            attention::status(db, &owner_device).await
        })
        .await
        .map_err(AuthError::from)
    }

    pub async fn submit<'a>(
        &'a self,
        access: &'a str,
        project: Option<&'a str>,
        method: Method,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> Result<Receipt, AuthError> {
        validate(method, args)?;
        let audience = if checklist_store_core::is_owner_token(access) {
            Audience::Owner
        } else if access.starts_with("agent.access.") {
            Audience::Agent
        } else {
            return Err(AuthError::Unauthenticated);
        };
        if !project_method(method) && project.is_some() {
            return Err(Error::InvalidInput.into());
        }
        if audience == Audience::Owner {
            return self
                .submit_owner(access, project, method, args, mutation)
                .await;
        }
        if mutation.signature.is_some() || !project_method(method) {
            return Err(Error::Unauthorized.into());
        }
        let project = project.ok_or(Error::InvalidInput)?;
        Ok(self
            .identity
            .submit_agent_boxed(
                access,
                AgentCommand {
                    project,
                    action: agent_action(method),
                    mutation,
                    args,
                },
                (project.to_owned(), args.clone(), method),
                |db, (project, args, method)| Box::pin(worker_command(db, project, args, *method)),
            )
            .await?)
    }

    async fn submit_owner<'a>(
        &'a self,
        access: &'a str,
        project: Option<&'a str>,
        method: Method,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> Result<Receipt, AuthError> {
        if method == Method::ApplyAnswer {
            return Err(Error::Unauthorized.into());
        }
        let command = OwnerCommand {
            method: method.name(),
            project,
            command_id: mutation.command_id,
            admission: mutation.admission,
            signature: mutation.signature,
            args,
            legacy_digest: None,
            removal_scope: RemovalScope::Store,
            removes_content: false,
        };
        let owned = args.clone();
        submit_backup_owner_command(self, access, command, method, owned).await
    }

    pub async fn read(
        &self,
        access: &str,
        project: Option<&str>,
        method: Method,
    ) -> Result<Value, AuthError> {
        match (project, method) {
            (Some(project), Method::RetentionStatus) => Ok(self
                .identity
                .with_agent_authority(access, project, agent_action(method), async |db| {
                    consent::status(db).await
                })
                .await?),
            (None, Method::RetentionGet | Method::RetentionStatus) => {
                self.owner_read(access, async |db| consent::status(db).await)
                    .await
            }
            _ => Err(Error::InvalidInput.into()),
        }
    }

    /// Client receipt for a currently complete managed generation.
    pub async fn receipt(&self, access: &str, backup_id: &str) -> Result<Value, AuthError> {
        if !identifier_valid(backup_id) {
            return Err(Error::InvalidInput.into());
        }
        self.owner_read(access, async |db| generations::receipt(db, backup_id).await)
            .await
    }

    async fn owner_read<T>(
        &self,
        access: &str,
        read: impl for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
    ) -> Result<T, AuthError> {
        let snapshot = self.authenticate_owner(access).await?;
        records::owner_read(&self.primary, &snapshot, read)
            .await
            .map_err(AuthError::from)
    }

    async fn authenticate_owner(&self, access: &str) -> Result<CredentialIdentity, AuthError> {
        let subject = self.identity.authenticate(access, Audience::Owner).await?;
        Ok(CredentialIdentity {
            audience: subject.audience(),
            id: subject.issuer_id().into(),
            principal: subject.principal().into(),
            generation: subject.generation(),
            epoch: subject.authority_epoch(),
        })
    }
}

fn project_method(method: Method) -> bool {
    matches!(
        method,
        Method::Create | Method::IncompletePreview | Method::IncompleteRetire | Method::ApplyAnswer
    )
}

async fn dismiss_attention_inner(
    records: &BackupRecords,
    access: &str,
    args: &Value,
    mutation: Mutation<'_>,
    failure: &str,
) -> Result<Receipt, AuthError> {
    let failure = failure.to_owned();
    records
        .identity
        .submit_owner(
            access,
            OwnerCommand {
                method: "backup_attention_dismiss",
                project: None,
                command_id: mutation.command_id,
                admission: mutation.admission,
                signature: mutation.signature,
                args,
                legacy_digest: None,
                removal_scope: RemovalScope::Store,
                removes_content: false,
            },
            move |db, owner| {
                let failure = failure.clone();
                Box::pin(async move {
                    records::dismiss_attention(db, &failure, owner.principal(), owner.proof_id())
                        .await
                })
            },
        )
        .await
}

async fn submit_backup_owner_command(
    records: &BackupRecords,
    access: &str,
    command: OwnerCommand<'_>,
    method: Method,
    owned: Value,
) -> Result<Receipt, AuthError> {
    records
        .identity
        .submit_owner(access, command, move |db, owner| {
            let args = owned.clone();
            Box::pin(async move { owner_command(db, method, &args, owner.proof_id()).await })
        })
        .await
}

fn agent_action(method: Method) -> AgentAction {
    AgentAction {
        method: method.name(),
        capability: method.name(),
        role: "worker",
        permission: if method == Method::RetentionStatus {
            Permission::Read
        } else {
            Permission::Write
        },
    }
}
