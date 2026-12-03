use super::{Fault, Method, bulk, context, decisions, deletion, examples, results, rework, rule};
use crate::{
    Error, Store,
    admission::{
        Access, Authorize, Caller, CommandId, CommandOutcome, IssuerKind, OperationRun, Receipt,
        RemovalScope, Scope, Terminal, TransactionWork, check_caller,
    },
    base::Lane,
    events::EventDraft,
    identity::{AgentAction, AuthError, IdentityService, Mutation, OwnerCommand, Subject},
    media_authoring::{Admission, records::body_for_storage},
    queues::{Lease, lock_lease, require_live_lease},
};
use checklist_domain::identity::{Audience, Permission, identifier_valid};
use ring::hmac;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;
use uuid::Uuid;

#[derive(Clone)]
pub struct MediaDecisions {
    store: Arc<Store>,
    identity: Arc<IdentityService>,
    key: hmac::Key,
    cursor_key: ring::aead::LessSafeKey,
    key_version: i32,
}

impl MediaDecisions {
    pub fn new(
        store: Arc<Store>,
        identity: Arc<IdentityService>,
        verifier: &[u8; 32],
        key_version: i32,
    ) -> Self {
        let root = hmac::Key::new(hmac::HMAC_SHA256, verifier);
        let key = hmac::sign(&root, b"checklist:media-authoring:v1");
        let cursor_key = hmac::sign(&root, b"checklist:media-decision-cursor:v1");
        Self {
            store,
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
            return Err(rule("INVALID_INPUT"));
        }
        method.validate(args).map_err(rule)?;
        let audience = audience(access, method)?;
        let subject = self.identity.authenticate(access, audience).await?;
        let command_id = mutation.command_id.parse::<CommandId>()?.to_string();
        let principal = subject.principal.clone();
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
                return Err(rule("INVALID_INPUT"));
            }
            self.identity
                .submit_agent(
                    access,
                    project,
                    action(method),
                    mutation.command_id,
                    mutation.admission,
                    args,
                    async move |db| work.clone().run(db, None).await,
                )
                .await?
        };
        self.check_deletion_receipt(&principal, &result.command_id)
            .await?;
        Ok(result)
    }

    async fn check_deletion_receipt(&self, principal: &str, command: &str) -> Result<(), Error> {
        let (mut db, _) = self.store.begin(Lane::Read).await?;
        let result = deletion::check_deletion_projection(&mut db, principal, command).await;
        db.commit().await?;
        result
    }

    /// Project the wait only after the caller has read the exact operation.
    pub async fn deletion_waiting_reason(
        &self,
        project: &str,
        operation: Uuid,
    ) -> Result<Option<&'static str>, Error> {
        let (mut db, _) = self.store.begin(Lane::Read).await?;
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
        let (mut db, _) = self.store.begin(Lane::Snapshot).await?;
        let data = deletion::project_deletion_result(&mut db, project, result).await?;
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
            return Err(rule("INVALID_INPUT"));
        }
        method.validate(args).map_err(rule)?;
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
        let (mut db, _) = self.store.begin(Lane::Snapshot).await?;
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
        use crate::admission::{OperationState, ReceiptBody, ReceiptOutcome};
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
        self.check_deletion_receipt(&subject.principal, command)
            .await?;
        if audience == Audience::Agent {
            return Ok(self
                .identity
                .with_agent_authority(access, project, action(method), async |db| {
                    receipt_body(db, project, command, payload, &subject).await
                })
                .await?);
        }
        let (mut db, _) = self.store.begin(Lane::Read).await?;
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
        match method {
            Method::BulkGet => bulk::read(db, project, args).await,
            Method::DecisionList => {
                decisions::list(db, project, args, &auth, &self.cursor_key).await
            }
            Method::ReworkPreview => rework::preview(db, project, args, &auth).await,
            Method::DeletionGet => deletion::read(db, project, args, &auth, &self.cursor_key).await,
            Method::ApprovedExamples => {
                examples::list(db, project, args, &auth, &self.cursor_key).await
            }
            _ => Err(rule("INVALID_INPUT")),
        }
    }

    /// Prepare against a fixed snapshot after the common runner starts the operation.
    pub async fn prepare_deletion(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        run: &OperationRun,
    ) -> Result<PreparedDeletion, Error> {
        let project = scope.project().ok_or(Error::InvalidInput)?;
        let (args, command_id, proof) = operation_intent(run, Method::RoundDelete)?;
        let auth = self.binding(caller, scope, proof)?;
        let started = std::time::Instant::now();
        let (mut db, _) = self.store.begin(Lane::Snapshot).await?;
        let plan = async {
            if live_scope(&mut db, caller, project).await? != scope {
                return Err(rule("FORBIDDEN"));
            }
            authorize(&mut db, &auth, Method::RoundDelete, project, command_id).await?;
            if deletion::resume_requested(&mut db, project, args).await? {
                Ok(deletion::Prepared::Resume)
            } else {
                deletion::prepare(&mut db, project, args, &auth, command_id)
                    .await
                    .map(Box::new)
                    .map(deletion::Prepared::New)
            }
        }
        .await;
        db.commit().await?;
        Ok(PreparedDeletion {
            command_id: command_id.to_owned(),
            proof,
            binding: auth.binding,
            intent: crate::admission::CommandDigest::from_normalized(
                Method::RoundDelete.name(),
                Some(project),
                args,
            )?,
            plan: Some(plan),
            elapsed: started.elapsed().as_secs_f64(),
        })
    }

    /// Drive the existing leased operation through separate bounded commits.
    /// A waiting deletion remains running for the dispatcher to resume.
    pub async fn finish_deletion(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
        mut prepared: PreparedDeletion,
    ) -> Result<DeletionProgress, Error> {
        loop {
            let progress = self
                .advance_deletion(caller, scope, run, lease, policy, &mut prepared)
                .await?;
            if progress != DeletionProgress::Committed {
                return Ok(progress);
            }
        }
    }

    /// One deletion pass, including the writer's fresh lease and grant fence.
    pub async fn advance_deletion(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
        prepared: &mut PreparedDeletion,
    ) -> Result<DeletionProgress, Error> {
        let project = scope.project().ok_or(Error::InvalidInput)?;
        let (args, command, proof) = operation_intent(run, Method::RoundDelete)?;
        let auth = self.binding(caller, scope, proof)?;
        let intent = crate::admission::CommandDigest::from_normalized(
            Method::RoundDelete.name(),
            Some(project),
            args,
        )?;
        if prepared.command_id != command
            || prepared.proof != proof
            || prepared.binding != auth.binding
            || prepared.intent != intent
        {
            return Err(Error::Conflict);
        }
        let operation: Uuid = lease.target_id.parse().map_err(|_| Error::LeaseLost)?;
        let context = deletion::Context {
            project,
            args,
            auth: &auth,
            command,
            operation,
            elapsed: prepared.elapsed,
        };
        let plan = match prepared.plan.as_ref().ok_or(Error::Conflict)? {
            Ok(plan) => plan,
            Err(_) => {
                let failed = prepared.plan.take().ok_or(Error::Conflict)?;
                self.store
                    .finish_operation(caller, scope, run, lease, policy, async |db| {
                        terminal(
                            db,
                            Method::RoundDelete,
                            project,
                            args,
                            &auth,
                            failed.map(|_| Value::Null),
                        )
                        .await
                    })
                    .await?;
                return Ok(DeletionProgress::Finished);
            }
        };
        let (mut db, installation) = self.store.begin(Lane::Write).await?;
        let admission = fence_deletion_writer(
            &mut db,
            &context,
            caller,
            scope,
            lease,
            policy,
            (installation.authority_epoch, self.store.identity()),
        )
        .await;
        if matches!(admission, Err(Error::ResultExpired)) {
            db.rollback().await?;
            self.store
                .finish_operation(caller, scope, run, lease, policy, async |_| {
                    Err(Error::ResultExpired)
                })
                .await?;
            return Ok(DeletionProgress::Finished);
        }
        admission?;
        let step = async {
            authorize(&mut db, &auth, Method::RoundDelete, project, command).await?;
            deletion::step(&mut db, &context, plan).await
        }
        .await;
        let terminal_result = match step {
            Ok(deletion::Step::Committed) => {
                require_live_lease(&mut db, lease).await?;
                crate::base::mark_semantic(&mut db).await?;
                db.commit().await?;
                return Ok(DeletionProgress::Committed);
            }
            Ok(deletion::Step::Refresh) => {
                db.rollback().await?;
                *prepared = self.prepare_deletion(caller, scope, run).await?;
                return Ok(DeletionProgress::Committed);
            }
            Ok(deletion::Step::Waiting(reason)) => {
                db.rollback().await?;
                return Ok(DeletionProgress::Waiting(reason));
            }
            Ok(deletion::Step::Ready(receipt)) => {
                require_live_lease(&mut db, lease).await?;
                db.commit().await?;
                Ok(receipt)
            }
            Err(error) => {
                db.rollback().await?;
                Err(error)
            }
        };
        self.store
            .finish_operation(caller, scope, run, lease, policy, async |db| {
                let result = async {
                    let journal = terminal_result?;
                    deletion::lock_graph(db, project).await?;
                    authorize(db, &auth, Method::RoundDelete, project, command).await?;
                    deletion::finalize(db, &context, plan, journal).await
                }
                .await;
                terminal(db, Method::RoundDelete, project, args, &auth, result).await
            })
            .await?;
        prepared.plan = None;
        Ok(DeletionProgress::Finished)
    }

    /// Publish the successor of the exact admitted source observation.
    pub async fn finish_successor(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
    ) -> Result<(), Error> {
        let method = Method::RoundSuccessor;
        let project = scope.project().ok_or(Error::InvalidInput)?;
        let (args, command, proof) = operation_intent(run, method)?;
        let auth = self.binding(caller, scope, proof)?;
        self.store.finish_operation(caller, scope, run, lease, policy, async |db| {
            let result = async {
                sqlx::query(
                    "SELECT singleton FROM checklist.epic_reference_fence WHERE singleton FOR SHARE",
                ).fetch_one(&mut *db).await?;
                crate::projects::lock_project_work(db, project).await?;
                authorize(db, &auth, method, project, command).await?;
                super::successor::apply(db, project, args, &auth).await
            }.await;
            terminal(db, method, project, args, &auth, result).await
        }).await
    }

    fn binding(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        proof: Option<Uuid>,
    ) -> Result<Admission, Error> {
        let Caller::Issuer {
            principal,
            id,
            kind,
            generation,
            authority_epoch,
        } = caller
        else {
            return Err(Error::Unauthorized);
        };
        let audience = match kind {
            IssuerKind::OwnerDevice => Audience::Owner,
            IssuerKind::AgentSession => Audience::Agent,
            _ => return Err(Error::Unauthorized),
        };
        Ok(Admission {
            binding: json!({"incarnation":self.store.identity().incarnation,"epoch":authority_epoch,
                "audience":audience,"issuer":id,"principal":principal,"generation":generation,
                "key_version":self.key_version,"project":scope.project(),"grant":scope.grant_generation()}),
            owner: audience == Audience::Owner,
            principal: principal.into(),
            issuer: id.into(),
            proof,
            key: self.key.clone(),
        })
    }
}

pub struct PreparedDeletion {
    command_id: String,
    proof: Option<Uuid>,
    binding: Value,
    intent: crate::admission::CommandDigest,
    plan: Option<Result<deletion::Prepared, Fault>>,
    elapsed: f64,
}

impl PreparedDeletion {
    pub(crate) fn import_blockers(&self) -> Vec<&str> {
        self.plan
            .as_ref()
            .and_then(|result| result.as_ref().ok())
            .map_or_else(Vec::new, deletion::import_blockers)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum DeletionProgress {
    Committed,
    Waiting(&'static str),
    Finished,
}

async fn fence_deletion_writer(
    db: &mut PgConnection,
    context: &deletion::Context<'_>,
    caller: Caller<'_>,
    scope: Scope<'_>,
    lease: &Lease,
    policy: &impl Authorize,
    (authority_epoch, identity): (i64, crate::base::Identity),
) -> Result<(), Error> {
    sqlx::query("SELECT epoch FROM checklist.store_removal_fence FOR UPDATE")
        .fetch_one(&mut *db)
        .await?;
    let epoch: i64 = sqlx::query_scalar(
        "SELECT epoch FROM checklist.project_removal_fences 
         WHERE project_id=$1 FOR UPDATE",
    )
    .bind(context.project)
    .fetch_one(&mut *db)
    .await?;
    check_caller(db, authority_epoch, caller, scope).await?;
    policy
        .authorize(
            db,
            caller,
            scope,
            Access::RunOperation {
                method: Method::RoundDelete.name(),
            },
        )
        .await?;
    let job = lock_lease(db, identity, lease).await?;
    if job.kind != "operation"
        || job.target_id != lease.target_id
        || job.dedupe_key != lease.target_id
    {
        return Err(Error::LeaseLost);
    }
    let captured: Option<i64> = sqlx::query_scalar(
        "SELECT o.captured_removal_epoch FROM checklist.operations o JOIN checklist.commands c
            USING(principal,command_id)
         JOIN checklist.internal_receipts r ON r.id='operation-authority:'||o.id::text
         WHERE o.id=$1 AND o.principal=$2 AND o.command_id=$3 AND o.project_id=$4
           AND o.state='running' AND o.method='media_round_delete' AND o.grant_generation=$5
           AND o.incarnation=$6 AND o.removal_scope='project' AND c.state='accepted'
           AND c.digest IS NOT DISTINCT FROM o.intent_digest AND c.method=o.method
           AND r.family='operation_authority' AND r.project_id=o.project_id AND r.subject_id=o.id::text
           AND r.state=$7 AND r.details->'identity'=$8",
    )
    .bind(context.operation).bind(caller.principal()).bind(context.command).bind(context.project)
    .bind(scope.grant_generation()).bind(identity.incarnation).bind(lease.epoch.to_string())
    .bind(json!({
        "issuer":context.auth.issuer,"kind":if context.auth.owner {"owner_device"} else {"agent_session"},
        "generation":context.auth.binding["generation"],"authority_epoch":authority_epoch
    })).fetch_optional(&mut *db).await?.flatten();
    match captured {
        None => return Err(Error::LeaseLost),
        Some(captured) if captured != epoch => return Err(Error::ResultExpired),
        Some(_) => {}
    }
    deletion::lock_graph(db, context.project).await
}

fn operation_intent(
    run: &OperationRun,
    method: Method,
) -> Result<(&Value, &str, Option<Uuid>), Error> {
    let crate::admission::ReceiptBody::Inline(intent) = &run.intent else {
        return Err(Error::Conflict);
    };
    if intent["method"] != method.name()
        && !(method == Method::RoundDelete && intent.get("method").is_none())
    {
        return Err(Error::Conflict);
    }
    let proof =
        serde_json::from_value(intent["owner_proof_id"].clone()).map_err(|_| Error::Conflict)?;
    Ok((
        &intent["args"],
        intent["command_id"].as_str().ok_or(Error::Conflict)?,
        proof,
    ))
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
    fn run(
        self,
        db: &mut PgConnection,
        owner: Option<crate::identity::VerifiedOwner>,
    ) -> crate::identity::CommandFuture<'_> {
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
            let proof = owner.as_ref().map(crate::identity::VerifiedOwner::proof_id);
            let auth = service.binding(caller, scope, proof)?;
            if matches!(method, Method::RoundDelete | Method::RoundSuccessor) {
                return Ok(TransactionWork::new(CommandOutcome::Queue {
                    intent: crate::admission::ReceiptBody::Inline(json!({
                        "args":args,"owner_proof_id":proof,"command_id":command_id,"method":method.name()
                    })),
                }));
            }
            sqlx::query(
                "SELECT singleton FROM checklist.epic_reference_fence WHERE singleton FOR SHARE",
            )
            .fetch_one(&mut *db)
            .await?;
            crate::projects::lock_project_work(db, &project).await?;
            let mut events = Vec::new();
            let applied = async {
                authorize(db, &auth, method, &project, &command_id).await?;
                match method {
                    Method::BulkPrepare => {
                        bulk::prepare(db, &project, &args, &auth, &command_id).await
                    }
                    Method::BulkApply => bulk::apply(db, &project, &args, &auth, &command_id).await,
                    Method::Decide
                    | Method::Suggest
                    | Method::AdoptSuggestion
                    | Method::Withdraw
                    | Method::DismissSuggestion => {
                        decisions::apply(db, &project, method, &args, &auth).await
                    }
                    Method::FollowUp | Method::ReworkCreate | Method::RoundFinish => {
                        rework::apply(db, &project, method, &args, &auth, &command_id, &mut events)
                            .await
                    }
                    Method::RoundSendResult => {
                        let owner = owner.as_ref().ok_or(Error::Unauthorized)?;
                        // Keep the message writer's future out of ordinary decision frames.
                        Box::pin(results::send(db, &project, &args, owner, &mut events)).await
                    }
                    Method::ContextApprove | Method::ContextReconcile => {
                        context::apply(db, &project, method, &args, &auth).await
                    }
                    _ => Err(rule("INVALID_INPUT")),
                }
            }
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

async fn terminal(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
    result: Result<Value, Fault>,
) -> Result<TransactionWork<Terminal>, Error> {
    use crate::admission::ReceiptBody;
    let data = match result {
        Ok(data) => data,
        Err(Fault::Rule(code, details)) => {
            return Ok(TransactionWork::new(Terminal::Failure {
                code: code.into(),
                body: Some(ReceiptBody::Inline(details)),
            }));
        }
        Err(Fault::Auth(error)) => return Err(error.into()),
    };
    let mut tx = TransactionWork::new(Terminal::Success(body_for_storage(db, &data).await?));
    let id = args["round_id"]
        .as_str()
        .or(data["round_id"].as_str())
        .or(data["id"].as_str())
        .unwrap_or(project);
    tx.events.push(EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(project.into()),
        entity_id: Some(id.into()),
        actor: auth.principal.clone(),
        kind: method.name().into(),
        entity_kind: Some(
            if args["round_id"].is_string() || method == Method::RoundSuccessor {
                "media_round"
            } else {
                "media_review_context"
            }
            .into(),
        ),
        entity_revision: (method != Method::RoundDelete)
            .then(|| data["revision"].as_i64())
            .flatten(),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: auth.proof,
        payload: json!({}),
    });
    tx.wake_jobs = method == Method::RoundDelete && data["cleanup_state"] == "pending";
    Ok(tx)
}

async fn authorize(
    db: &mut PgConnection,
    auth: &Admission,
    method: Method,
    project: &str,
    command_id: &str,
) -> Result<(), Fault> {
    let state: (bool, bool) = sqlx::query_as(
        "SELECT archived,agent_rule_changes='allowed' FROM checklist.projects WHERE id=$1",
    )
    .bind(project)
    .fetch_optional(&mut *db)
    .await?
    .ok_or(Error::NotFound)?;
    if state.0 {
        return Err(rule("PROJECT_ARCHIVED"));
    }
    if let Some(proof) = auth.proof {
        let verified: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.owner_proofs WHERE challenge_id=$1 AND principal=$2
             AND project_id=$3 AND action=$4 AND command_id=$5)",
        ).bind(proof).bind(&auth.principal).bind(project).bind(method.name())
            .bind(command_id.parse::<Uuid>().map_err(|_| Error::InvalidInput)?).fetch_one(db).await?;
        if !auth.owner || !method.owner() || !verified {
            return Err(Error::Unauthorized.into());
        }
    } else if auth.owner || !method.worker() {
        return Err(rule("FORBIDDEN"));
    } else if method.setting() && !state.1 {
        return Err(rule("HUMAN_CHANNEL_REQUIRED"));
    }
    Ok(())
}

fn caller(subject: &Subject) -> Caller<'_> {
    Caller::Issuer {
        principal: &subject.principal,
        id: &subject.id,
        generation: subject.generation,
        authority_epoch: subject.epoch,
        kind: if subject.audience == Audience::Owner {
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
            .ok_or_else(|| rule("FORBIDDEN"))
    } else if access.starts_with("agent.access.") {
        method
            .worker()
            .then_some(Audience::Agent)
            .ok_or_else(|| rule("FORBIDDEN"))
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

async fn live_scope<'a>(
    db: &mut PgConnection,
    caller: Caller<'_>,
    project: &'a str,
) -> Result<Scope<'a>, Error> {
    let Caller::Issuer { id, .. } = caller else {
        return Err(Error::Unauthorized);
    };
    let epoch: i64 = sqlx::query_scalar(
        "SELECT authority_epoch::bigint FROM checklist.installation WHERE singleton",
    )
    .fetch_one(&mut *db)
    .await?;
    check_caller(db, epoch, caller, Scope::Installation).await?;
    let grant_generation: i64 = sqlx::query_scalar(
        "SELECT generation::bigint FROM checklist.project_grants WHERE issuer_id=$1 AND project_id=$2 AND revoked_at IS NULL FOR SHARE",
    ).bind(id).bind(project).fetch_optional(&mut *db).await?.ok_or(Error::Unauthorized)?;
    Ok(Scope::Project {
        id: project,
        grant_generation,
    })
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
    ).bind(project).bind(&subject.principal).bind(command).bind(payload).fetch_one(&mut *db).await?;
    if !live {
        return Err(Error::ResultExpired);
    }
    crate::projects::read_receipt_payload(db, payload).await
}
