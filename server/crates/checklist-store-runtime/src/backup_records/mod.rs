//! Backup records and operator-worker boundaries. Object I/O belongs to 4B.

use checklist_store_records_service::backup_records as records;
use records::{consent, owner_command, worker_command};

pub use checklist_store_records::backup_records::reconcile_captured_backup_operations;
pub use checklist_store_records::backup_records::validation::{prune_args, restore_args, validate};
pub use checklist_store_records::backup_records::{
    PruneError, RETENTION_JOB_KIND, Retirement, Selection, VerifiedBackup, admit_prune,
    complete_prune_member, finish_retirement, lock, next_prune_member, prune_preview,
    require_worker_storage_policy, retiring, scan_prune_preview, stage_prune, stage_prune_batch,
};
use checklist_store_records::backup_records::{attention, generations, validation::id};
pub use records::{
    PreviewProject, PreviewSummary, RestoreResult, RestoreSelection, UnavailableContent,
    VerifiedRestore, begin_restore, finish_restore, release_restore_hold, verify_isolated_restore,
};

use crate::{
    Error, Store,
    admission::{Receipt, RemovalScope},
    identity::{AgentAction, AuthError, IdentityService, Mutation, OwnerCommand},
};
use checklist_domain::{
    backup_records::Method,
    identity::{Audience, Permission, identifier_valid},
};
use serde_json::Value;
use sqlx::PgConnection;
use std::sync::Arc;

#[derive(Clone)]
pub struct BackupRecords {
    store: Arc<Store>,
    identity: Arc<IdentityService>,
}

impl BackupRecords {
    pub fn new(store: Arc<Store>, identity: Arc<IdentityService>) -> Self {
        Self { store, identity }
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
        self.identity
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
                        records::dismiss_attention(
                            db,
                            &failure,
                            owner.principal(),
                            owner.proof_id(),
                        )
                        .await
                    })
                },
            )
            .await
    }

    pub async fn storage_status(&self, access: &str) -> Result<Value, AuthError> {
        self.owner_read(access, async |db| attention::status(db).await)
            .await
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
        let audience = if access.starts_with("owner.access.") {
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
                crate::identity::AgentCommand {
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
        self.identity
            .submit_owner(access, command, move |db, owner| {
                let args = owned.clone();
                Box::pin(async move { owner_command(db, method, &args, owner.proof_id()).await })
            })
            .await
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
        let subject = self.identity.authenticate(access, Audience::Owner).await?;
        let snapshot = checklist_store_identity::CredentialIdentity {
            audience: subject.audience(),
            id: subject.issuer_id().into(),
            principal: subject.principal().into(),
            generation: subject.generation(),
            epoch: subject.authority_epoch(),
        };
        records::owner_read(&self.store.primary, &snapshot, read)
            .await
            .map_err(AuthError::from)
    }
}

fn project_method(method: Method) -> bool {
    matches!(
        method,
        Method::Create | Method::IncompletePreview | Method::IncompleteRetire | Method::ApplyAnswer
    )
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

pub use records::publish_verified_backup;
