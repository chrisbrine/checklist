//! Backup records and operator-worker boundaries. Object I/O belongs to 4B.

mod consent;
mod generations;
mod restore;

pub use generations::{
    PruneError, RETENTION_JOB_KIND, Retirement, Selection, VerifiedBackup, admit_prune,
    finish_retirement, prune_preview, publish_verified_backup, retiring, scan_prune_preview,
    stage_prune,
};
pub use restore::{
    PreviewProject, PreviewSummary, RestoreResult, RestoreSelection, UnavailableContent,
    VerifiedRestore, begin_restore, finish_restore, release_restore_hold,
};

use crate::{
    Error, Store,
    admission::{
        Caller, CommandOutcome, IssuerKind, Receipt, ReceiptBody, RemovalScope, Scope, Terminal,
        TransactionWork, check_caller,
    },
    base::Lane,
    events::EventDraft,
    identity::{AgentAction, AuthError, IdentityService, Mutation, OwnerCommand, VerifiedOwner},
};
use checklist_domain::{
    backup_records::{Method, RestoreArguments, Rule},
    identity::{Audience, Digest, Permission, identifier_valid},
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
pub struct BackupRecords {
    store: Arc<Store>,
    identity: Arc<IdentityService>,
}

impl BackupRecords {
    pub fn new(store: Arc<Store>, identity: Arc<IdentityService>) -> Self {
        Self { store, identity }
    }

    pub async fn submit(
        &self,
        access: &str,
        project: Option<&str>,
        method: Method,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, AuthError> {
        validate(method, args)?;
        let audience = if access.starts_with("owner.access.") {
            Audience::Owner
        } else if access.starts_with("agent.access.") {
            Audience::Agent
        } else {
            return Err(AuthError::Unauthenticated);
        };
        if !matches!(
            method,
            Method::Create
                | Method::IncompletePreview
                | Method::IncompleteRetire
                | Method::ApplyAnswer
        ) && project.is_some()
        {
            return Err(Error::InvalidInput.into());
        }
        if audience == Audience::Owner {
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
            return self
                .identity
                .submit_owner(access, command, move |db, owner| {
                    let args = owned.clone();
                    Box::pin(async move { owner_command(db, method, &args, &owner).await })
                })
                .await;
        }
        if mutation.signature.is_some()
            || !matches!(
                method,
                Method::Create
                    | Method::IncompletePreview
                    | Method::IncompleteRetire
                    | Method::ApplyAnswer
            )
        {
            return Err(Error::Unauthorized.into());
        }
        let project = project.ok_or(Error::InvalidInput)?;
        let subject = self.identity.authenticate(access, Audience::Agent).await?;
        let principal = &subject.principal;
        Ok(self
            .identity
            .submit_agent(
                access,
                project,
                agent_action(method),
                mutation.command_id,
                mutation.admission,
                args,
                async move |db| {
                    if method == Method::ApplyAnswer {
                        return consent::apply(
                            db,
                            project,
                            id(args, "request_id")?,
                            id(args, "response_id")?,
                            principal,
                        )
                        .await;
                    }
                    require_worker_storage_policy(db, project).await?;
                    Ok(queue(method, args, None))
                },
            )
            .await?)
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
        let (mut db, current) = self.store.begin(Lane::Snapshot).await?;
        check_caller(
            &mut db,
            current.authority_epoch,
            Caller::Issuer {
                id: &subject.id,
                principal: &subject.principal,
                generation: subject.generation,
                authority_epoch: subject.epoch,
                kind: IssuerKind::OwnerDevice,
            },
            Scope::Installation,
        )
        .await?;
        let data = read(&mut db).await?;
        db.commit().await.map_err(Error::from)?;
        Ok(data)
    }
}

/// Worker policy must also be rechecked at publication by the 4B worker
/// policy, inside the terminal transaction.
pub async fn require_worker_storage_policy(
    db: &mut PgConnection,
    project: &str,
) -> Result<(), Error> {
    let allowed: Option<bool> = sqlx::query_scalar(
        "SELECT agent_rule_changes='allowed' AND NOT archived FROM checklist.projects WHERE id=$1 FOR SHARE",
    ).bind(project).fetch_optional(db).await?;
    if allowed == Some(true) {
        Ok(())
    } else {
        Err(Error::Unauthorized)
    }
}

/// Acquired after ordinary operation and project fences, before capture,
/// retention decisions, restore holds and independent proof pins.
pub async fn lock(db: &mut PgConnection) -> Result<(), Error> {
    sqlx::query("SELECT checklist.lock_backup_records()")
        .execute(db)
        .await?;
    Ok(())
}

/// Run inside isolated import before rotating authority. The move verifier
/// supplies the enclosing incarnation sealed by the captured source manifest.
pub async fn reconcile_captured_backup_operations(
    db: &mut PgConnection,
    verified_source_incarnation: Uuid,
) -> Result<i64, Error> {
    if verified_source_incarnation.is_nil() {
        return Err(Error::InvalidInput);
    }
    Ok(
        sqlx::query_scalar("SELECT checklist.reconcile_captured_backup_operations($1)")
            .bind(verified_source_incarnation)
            .fetch_one(db)
            .await?,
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

fn decode<T: DeserializeOwned>(args: &Value) -> Result<T, Error> {
    serde_json::from_value(args.clone()).map_err(|_| Error::InvalidInput)
}

pub fn restore_args(method: Method, args: &Value) -> Result<RestoreSelection, Error> {
    let input: RestoreArguments = decode(args)?;
    let source = input.source().ok_or(Error::InvalidInput)?;
    let backup = args.get("backup_id");
    let upload = args.get("staged_upload_id");
    match &source {
        checklist_domain::backup_records::RestoreSource::BackupId(_) if upload.is_none() => {}
        checklist_domain::backup_records::RestoreSource::StagedUploadId(id)
            if backup.is_none() && upload == Some(&json!(id)) => {}
        _ => return Err(Error::InvalidInput),
    }
    match method {
        Method::RestorePreview
            if !args
                .as_object()
                .is_some_and(|args| args.contains_key("manifest_sha256")) => {}
        Method::RestoreCreate if input.manifest_sha256.is_some() => {}
        _ => return Err(Error::InvalidInput),
    }
    if input
        .manifest_sha256
        .is_some_and(|digest| args["manifest_sha256"] != digest.to_string())
    {
        return Err(Error::InvalidInput);
    }
    Ok(RestoreSelection {
        source,
        expected_manifest: input.manifest_sha256,
    })
}

fn fields(args: &Value, allowed: &[&str]) -> Result<(), Error> {
    if args
        .as_object()
        .is_some_and(|object| object.keys().all(|key| allowed.contains(&key.as_str())))
    {
        Ok(())
    } else {
        Err(Error::InvalidInput)
    }
}

fn id<'a>(args: &'a Value, name: &str) -> Result<&'a str, Error> {
    args[name]
        .as_str()
        .filter(|value| identifier_valid(value))
        .ok_or(Error::InvalidInput)
}

fn digest(args: &Value) -> Result<Digest, Error> {
    let raw = args["preview_sha256"].as_str().ok_or(Error::InvalidInput)?;
    let digest: Digest = decode(&args["preview_sha256"])?;
    if raw != digest.to_string() {
        return Err(Error::InvalidInput);
    }
    Ok(digest)
}

fn flag(args: &Value, key: &str) -> Result<bool, Error> {
    args.get(key).map_or(Ok(false), |value| {
        value.as_bool().ok_or(Error::InvalidInput)
    })
}

pub fn validate(method: Method, args: &Value) -> Result<(), Error> {
    match method {
        Method::Create => {
            fields(args, &["qualification_name", "reason"])?;
            if args
                .get("reason")
                .is_some_and(|v| v.as_str().is_none_or(|text| text.len() > 2000))
                || args.get("qualification_name").is_some_and(|v| {
                    v.as_str().is_none_or(|name| {
                        name.is_empty()
                            || name.len() > 64
                            || !name
                                .bytes()
                                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
                    })
                })
            {
                return Err(Error::InvalidInput);
            }
        }
        Method::Pin => {
            fields(args, &["backup_id", "pinned", "retire_upgrade_protection"])?;
            id(args, "backup_id")?;
            let pinned = args["pinned"].as_bool().ok_or(Error::InvalidInput)?;
            if flag(args, "retire_upgrade_protection")? && pinned {
                return Err(Error::InvalidInput);
            }
        }
        Method::RetentionSet => {
            if !decode::<Rule>(args)?.valid() {
                return Err(Error::InvalidInput);
            }
        }
        Method::ApplyAnswer => {
            fields(args, &["request_id", "response_id"])?;
            id(args, "request_id")?;
            id(args, "response_id")?;
        }
        Method::RestorePreview | Method::RestoreCreate => {
            restore_args(method, args)?;
        }
        Method::Prune
        | Method::PrunePreview
        | Method::IncompleteRetire
        | Method::IncompletePreview => {
            prune_args(method, args)?;
        }
        Method::RetentionStatus | Method::RetentionGet => return Err(Error::InvalidInput),
    }
    Ok(())
}

pub fn prune_args(method: Method, args: &Value) -> Result<(Selection, Option<Digest>), Error> {
    let selection = match method {
        Method::Prune | Method::PrunePreview => {
            if flag(args, "include_unrecorded")? {
                Selection::IncludeIncomplete
            } else {
                Selection::Complete
            }
        }
        Method::IncompleteRetire | Method::IncompletePreview => Selection::IncompleteOnly,
        _ => return Err(Error::InvalidInput),
    };
    let reviewed = match method {
        Method::Prune => {
            fields(args, &["preview_sha256", "include_unrecorded"])?;
            Some(digest(args)?)
        }
        Method::PrunePreview => {
            fields(args, &["include_unrecorded"])?;
            None
        }
        Method::IncompleteRetire => {
            fields(args, &["preview_sha256"])?;
            Some(digest(args)?)
        }
        Method::IncompletePreview => {
            fields(args, &[])?;
            None
        }
        _ => return Err(Error::InvalidInput),
    };
    Ok((selection, reviewed))
}

async fn owner_command(
    db: &mut PgConnection,
    method: Method,
    args: &Value,
    owner: &VerifiedOwner,
) -> Result<TransactionWork<CommandOutcome>, Error> {
    match method {
        Method::RetentionSet => consent::set(db, decode(args)?, owner).await,
        Method::Pin => Ok(success(
            generations::pin(
                db,
                id(args, "backup_id")?,
                flag(args, "pinned")?,
                flag(args, "retire_upgrade_protection")?,
            )
            .await?,
        )),
        Method::RestoreCreate | Method::RestorePreview => {
            if let Err(refusal) =
                restore::preflight_source(db, &restore_args(method, args)?).await?
            {
                return Ok(TransactionWork::new(CommandOutcome::Complete(refusal)));
            }
            Ok(queue(method, args, Some(owner.proof_id())))
        }
        _ => Ok(queue(method, args, Some(owner.proof_id()))),
    }
}

fn queue(method: Method, args: &Value, proof: Option<Uuid>) -> TransactionWork<CommandOutcome> {
    TransactionWork::new(CommandOutcome::Queue {
        intent: ReceiptBody::Inline(json!({
            "method":method.name(),"args":args,"owner_proof_id":proof,
        })),
    })
}

fn success(data: Value) -> TransactionWork<CommandOutcome> {
    TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(data),
    )))
}

fn terminal_success(data: Value) -> TransactionWork<Terminal> {
    TransactionWork::new(Terminal::Success(ReceiptBody::Inline(data)))
}

fn event(
    project: Option<&str>,
    entity: Option<&str>,
    actor: &str,
    kind: &str,
    proof: Option<Uuid>,
    payload: Value,
) -> EventDraft {
    EventDraft {
        id: Uuid::new_v4(),
        project_id: project.map(str::to_owned),
        entity_id: entity.map(str::to_owned),
        actor: actor.into(),
        kind: kind.into(),
        entity_kind: None,
        entity_revision: None,
        visibility: if project.is_some() {
            "project"
        } else {
            "owner"
        }
        .into(),
        visibility_key: None,
        owner_proof_id: proof,
        payload,
    }
}
