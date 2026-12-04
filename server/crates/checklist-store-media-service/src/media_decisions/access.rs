use super::{DecisionContext, live_scope, terminal};
use super::{DeletionProgress, DeletionRun, PreparedDeletion};
use crate::media_authoring as media;
use checklist_domain::identity::{Audience, Permission, identifier_valid};
use checklist_store_admission::{
    AdmissionStore, Authorize, Caller, CommandId, CommandOutcome, IssuerKind, OperationRun,
    Receipt, RemovalScope, Scope, Terminal, TransactionWork, queues::Lease,
};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_identity_access::{
    AgentAction, AgentCommand, AuthError, CommandFuture, IdentityService, Mutation, OwnerCommand,
    Subject, VerifiedOwner,
};
use checklist_store_media_authoring::Admission;
use checklist_store_media_decisions as engine;
use checklist_store_media_decisions::{Fault, Method};
use checklist_store_project_service::projects::ProjectHooks;
use engine::ReworkWrite;
use ring::hmac;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use uuid::Uuid;

use super::access_effects as effects;

#[derive(Clone)]
pub struct MediaDecisions {
    primary: Arc<Primary>,
    admission: Arc<AdmissionStore>,
    hooks: &'static dyn ProjectHooks,
    identity: Arc<IdentityService>,
    key: hmac::Key,
    cursor_key: ring::aead::LessSafeKey,
    key_version: i32,
}

impl MediaDecisions {
    pub fn new(
        primary: Arc<Primary>,
        admission: Arc<AdmissionStore>,
        hooks: &'static dyn ProjectHooks,
        identity: Arc<IdentityService>,
        verifier: &[u8; 32],
        key_version: i32,
    ) -> Self {
        let root = hmac::Key::new(hmac::HMAC_SHA256, verifier);
        let key = hmac::sign(&root, b"checklist:media-authoring:v1");
        let cursor_key = hmac::sign(&root, b"checklist:media-decision-cursor:v1");
        Self {
            primary,
            admission,
            hooks,
            identity,
            key: hmac::Key::new(hmac::HMAC_SHA256, key.as_ref()),
            cursor_key: ring::aead::LessSafeKey::new(
                ring::aead::UnboundKey::new(&ring::aead::AES_256_GCM, cursor_key.as_ref())
                    .expect("SHA-256"),
            ),
            key_version,
        }
    }

    pub async fn write(
        &self,
        access: &str,
        method: Method,
        project: &str,
        args: &Value,
        mutation: Mutation<'_>,
    ) -> Result<Receipt, Fault> {
        if method.read() || !identifier_valid(project) {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        method.validate(args).map_err(Fault::rule)?;
        let audience = audience(access, method)?;
        let subject = self.identity.authenticate(access, audience).await?;
        let command_id = mutation.command_id.parse::<CommandId>()?.to_string();
        let principal = subject.principal().to_owned();
        let work = Work {
            service: self.clone(),
            method,
            subject: Arc::new(subject),
            project: project.into(),
            args: args.clone(),
            command_id,
        };
        let result = if audience == Audience::Owner {
            let command = OwnerCommand {
                method: method.name(),
                project: Some(project),
                command_id: mutation.command_id,
                admission: mutation.admission,
                signature: mutation.signature,
                args,
                legacy_digest: None,
                removal_scope: RemovalScope::Project,
                removes_content: method == Method::RoundDelete,
            };
            self.identity
                .submit_owner(access, command, move |db, proof| {
                    work.clone().run(db, Some(proof))
                })
                .await?
        } else {
            if mutation.signature.is_some() {
                return Err(Fault::rule("INVALID_INPUT"));
            }
            self.identity
                .submit_agent(
                    access,
                    AgentCommand {
                        project,
                        action: action(method),
                        mutation,
                        args,
                    },
                    async move |db| work.clone().run(db, None).await,
                )
                .await?
        };
        self.check_deletion_receipt(&principal, &result.command_id)
            .await?;
        Ok(result)
    }

    async fn check_deletion_receipt(&self, principal: &str, command: &str) -> Result<(), Error> {
        let (mut db, _) = self.primary.begin(Lane::Read).await?;
        let result = engine::check_deletion_projection(&mut db, principal, command).await;
        db.commit().await?;
        result
    }

    /// Project the wait only after the caller has read the exact operation.
    pub async fn deletion_waiting_reason(
        &self,
        project: &str,
        operation: Uuid,
    ) -> Result<Option<&'static str>, Error> {
        let (mut db, _) = self.primary.begin(Lane::Read).await?;
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.storage_jobs j JOIN checklist.operations o ON o.id=$2
             WHERE j.project_id=$1 AND j.cause='media_round_delete' AND j.state IN ('preparing','deleting')
               AND (j.summary->>'operation')=o.id::text AND j.summary->>'phase'='recovery'
               AND o.project_id=j.project_id AND o.state='running')",
        ).bind(project).bind(operation).fetch_one(&mut *db).await?;
        db.commit().await?;
        Ok(waiting.then_some("media_import_recovery"))
    }

    /// Hydrate an already authorized canonical deletion result.
    pub async fn deletion_result(&self, project: &str, result: Value) -> Result<Value, Fault> {
        let (mut db, _) = self.primary.begin(Lane::Snapshot).await?;
        let data = engine::project_deletion_result(&mut db, project, result).await?;
        db.commit().await?;
        Ok(data)
    }

    pub async fn read(
        &self,
        access: &str,
        method: Method,
        project: &str,
        args: &Value,
    ) -> Result<Value, Fault> {
        if !method.read() || !identifier_valid(project) {
            return Err(Fault::rule("INVALID_INPUT"));
        }
        method.validate(args).map_err(Fault::rule)?;
        let audience = audience(access, method)?;
        let subject = self.identity.authenticate(access, audience).await?;
        if audience == Audience::Agent {
            return self
                .identity
                .with_agent_authority(access, project, action(method), async |db| {
                    Ok(self.read_bound(db, method, project, args, &subject).await)
                })
                .await?;
        }
        let (mut db, _) = self.primary.begin(Lane::Snapshot).await?;
        let data = self
            .read_bound(&mut db, method, project, args, &subject)
            .await?;
        db.commit().await?;
        Ok(data)
    }

    /// Hydrate only the exact scoped, still-retained command receipt.
    pub async fn receipt_payload(
        &self,
        access: &str,
        method: Method,
        project: &str,
        command: &str,
        payload: Uuid,
    ) -> Result<Value, Fault> {
        let audience = audience(access, method)?;
        let receipt = if audience == Audience::Owner {
            self.identity
                .owner_receipt(access, Some(project), command)
                .await?
        } else {
            self.identity
                .agent_receipt(access, project, action(method), command)
                .await?
        };
        use checklist_store_admission::{OperationState, ReceiptBody, ReceiptOutcome};
        let exact = match receipt.outcome {
            ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Payload(id))) => id == payload,
            ReceiptOutcome::Operation(op) => {
                matches!(op.state, OperationState::Succeeded(ReceiptBody::Payload(id)) if id == payload)
            }
            _ => false,
        };
        if !exact {
            return Err(Error::ResultExpired.into());
        }
        let subject = self.identity.authenticate(access, audience).await?;
        self.check_deletion_receipt(subject.principal(), command)
            .await?;
        if audience == Audience::Agent {
            return Ok(self
                .identity
                .with_agent_authority(access, project, action(method), async |db| {
                    receipt_body(db, project, command, payload, &subject).await
                })
                .await?);
        }
        let (mut db, _) = self.primary.begin(Lane::Read).await?;
        let data = receipt_body(&mut db, project, command, payload, &subject).await?;
        db.commit().await?;
        Ok(data)
    }

    async fn read_bound(
        &self,
        db: &mut PgConnection,
        method: Method,
        project: &str,
        args: &Value,
        subject: &Subject,
    ) -> Result<Value, Fault> {
        let caller = caller(subject);
        let scope = live_scope(db, caller, project).await?;
        let auth = self.binding(caller, scope, None)?;
        engine::read(db, method, project, args, &auth, &self.cursor_key).await
    }

    /// Prepare against a fixed snapshot after the common runner starts the operation.
    pub async fn prepare_deletion(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        run: &OperationRun,
    ) -> Result<PreparedDeletion, Error> {
        self.execution_context()
            .prepare_deletion(caller, scope, run)
            .await
    }
    pub async fn advance_deletion(
        &self,
        request: DeletionRun<'_, impl Authorize>,
        prepared: &mut PreparedDeletion,
    ) -> Result<DeletionProgress, Error> {
        self.execution_context()
            .advance_deletion(request, prepared)
            .await
    }
    pub async fn finish_successor(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
    ) -> Result<(), Error> {
        self.execution_context()
            .finish_successor(DeletionRun {
                caller,
                scope,
                run,
                lease,
                policy,
            })
            .await
    }
    fn execution_context(&self) -> DecisionContext<'_> {
        DecisionContext {
            primary: &self.primary,
            admission: &self.admission,
            key: &self.key,
            key_version: self.key_version,
        }
    }

    fn binding(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        proof: Option<Uuid>,
    ) -> Result<Admission, Error> {
        media::binding(
            caller,
            scope,
            proof,
            self.primary.identity().incarnation,
            self.key_version,
            &self.key,
        )
    }
}

#[derive(Clone)]
struct Work {
    service: MediaDecisions,
    method: Method,
    subject: Arc<Subject>,
    project: String,
    args: Value,
    command_id: String,
}

impl Work {
    fn run(self, db: &mut PgConnection, owner: Option<VerifiedOwner>) -> CommandFuture<'_> {
        Box::pin(async move {
            let Self {
                service,
                method,
                subject,
                project,
                args,
                command_id,
            } = self;
            let caller = caller(&subject);
            let scope = live_scope(db, caller, &project).await?;
            let proof = owner.as_ref().map(VerifiedOwner::proof_id);
            let auth = service.binding(caller, scope, proof)?;
            if matches!(method, Method::RoundDelete | Method::RoundSuccessor) {
                return Ok(TransactionWork::new(CommandOutcome::Queue {
                    intent: checklist_store_admission::ReceiptBody::Inline(json!({
                        "args":args,"owner_proof_id":proof,"command_id":command_id,"method":method.name()
                    })),
                }));
            }
            sqlx::query(
                "SELECT singleton FROM checklist.epic_reference_fence WHERE singleton FOR SHARE",
            )
            .fetch_one(&mut *db)
            .await?;
            checklist_store_core::lock_project_work(db, &project).await?;
            let mut events = Vec::new();
            let write = ReworkWrite {
                project: &project,
                method,
                args: &args,
                auth: &auth,
            };
            let applied = effects::apply_decision_command(
                db,
                write,
                &command_id,
                owner.as_ref(),
                service.hooks,
                &mut events,
            )
            .await;
            let mut tx = terminal(db, method, &project, &args, &auth, applied).await?;
            tx.events.splice(0..0, events);
            Ok(TransactionWork {
                outcome: CommandOutcome::Complete(tx.outcome),
                events: tx.events,
                protected_refcount: tx.protected_refcount,
                wake_jobs: tx.wake_jobs,
            })
        })
    }
}

fn caller(subject: &Subject) -> Caller<'_> {
    Caller::Issuer {
        principal: subject.principal(),
        id: subject.issuer_id(),
        generation: subject.generation(),
        authority_epoch: subject.authority_epoch(),
        kind: if subject.audience() == Audience::Owner {
            IssuerKind::OwnerDevice
        } else {
            IssuerKind::AgentSession
        },
    }
}

fn audience(access: &str, method: Method) -> Result<Audience, Fault> {
    if access.starts_with("owner.access.") {
        method
            .owner()
            .then_some(Audience::Owner)
            .ok_or_else(|| Fault::rule("FORBIDDEN"))
    } else if access.starts_with("agent.access.") {
        method
            .worker()
            .then_some(Audience::Agent)
            .ok_or_else(|| Fault::rule("FORBIDDEN"))
    } else {
        Err(AuthError::Unauthenticated.into())
    }
}

fn action(method: Method) -> AgentAction {
    AgentAction {
        method: method.name(),
        capability: method.name(),
        role: "worker",
        permission: if method.read() {
            Permission::Read
        } else {
            Permission::Write
        },
    }
}

async fn receipt_body(
    db: &mut PgConnection,
    project: &str,
    command: &str,
    payload: Uuid,
    subject: &Subject,
) -> Result<Value, Error> {
    sqlx::query("SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1 FOR SHARE")
        .bind(project)
        .fetch_one(&mut *db)
        .await?;
    live_scope(db, caller(subject), project).await?;
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.commands WHERE project_id=$1 AND principal=$2
            AND command_id=$3 AND state='succeeded' AND payload_id=$4 AND (replay_until>clock_timestamp() OR protected_refcount>0))",
    ).bind(project).bind(subject.principal()).bind(command).bind(payload).fetch_one(&mut *db).await?;
    if !live {
        return Err(Error::ResultExpired);
    }
    checklist_store_admission::read_receipt_payload(db, payload).await
}
