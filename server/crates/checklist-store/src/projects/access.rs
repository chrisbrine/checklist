//! Apply 5A's actual credential and grant checks to package 3A's fragment.

use super::{
    AgentAction, IdentityService, OwnerCommand, Subject, check_agent_project, project_generation,
};
use crate::{
    Error,
    admission::{
        Access, Authorize, Caller, OperationState, Receipt, ReceiptBody, ReceiptOutcome,
        RemovalScope, Scope, Terminal,
    },
    base::Lane,
    identity::{AuthError, Mutation},
    projects::{self, Actor, Read, ReadError, ReadState, ResourceView},
    queues::Lease,
};
use checklist_domain::identity::{Audience, Permission};
use serde_json::{Value, json};
use uuid::Uuid;

impl IdentityService {
    pub async fn read_project_resource(
        &self,
        access: &str,
        read: Read<'_>,
        args: &Value,
    ) -> Result<ResourceView, ReadError> {
        let audience = request_audience(access)?;
        let (mut tx, installation) = self.store.begin(Lane::Snapshot).await?;
        let subject = self
            .check_access(&mut tx, access, audience, installation.authority_epoch)
            .await?;
        let owner = audience == Audience::Owner;
        if !owner && args.get("view").is_some() {
            return Err(Error::Unauthorized.into());
        }

        let mut grants = Vec::new();
        if let Some(project) = read.project() {
            let generation = project_generation(&mut tx, &subject, project).await?;
            if !owner {
                check_agent_project(
                    &mut tx,
                    &subject,
                    Scope::Project {
                        id: project,
                        grant_generation: generation,
                    },
                    action(read.method(), Permission::Read),
                )
                .await?;
            }
            grants.push((project.to_owned(), generation));
        } else {
            grants = crate::identity::assembly::grants(
                &mut tx, &subject, None, Some(action(read.method(), Permission::Read)),
            ).await?;
        }
        // Derive a separate key from the installation's identity verifier key.
        // This binds all replicas sharing that configured key and store.
        let signed = ring::hmac::sign(&self.key, b"checklist:3A:projection-cursors:v1");
        let read_state = ReadState {
            owner,
            grants: &grants,
            binding: json!([
                self.store.identity().incarnation,
                installation.authority_epoch,
                audience,
                subject.id,
                subject.generation,
                self.key_version,
                grants
            ]),
            key: signed.as_ref(),
        };
        if let Read::Triages(project) = read {
            let mut view = crate::triages::list(&mut tx, project, args, &read_state.binding).await?;
            if owner && let Some(triage) = view.data["groups"][0]["id"].as_str()
                .filter(|_| args["triage_id"].is_string()).map(str::to_owned)
            {
                view.data["owner_note_destination"] = crate::communication::owner_note_destination(
                    &mut tx, project, &triage, false,
                ).await?;
                view.etag = crate::triages::etag(&read_state.binding, project, args, &view.data)?;
            }
            tx.commit().await?;
            return Ok(view);
        }
        let (result, content) = match read {
            Read::Ticket(project, task) => {
                let mut data = self.store.cached_ticket(&mut tx, project, task).await?;
                projects::project_ticket(&mut tx, project, &mut data, owner, self.t3_origin()).await?;
                (data, None)
            }
            Read::Tickets(project) => {
                let (page, content) =
                    crate::tickets::page(&mut tx, project, args, &read_state).await?;
                (page, Some(content))
            }
            _ => (
                projects::read(&mut tx, read, args, &read_state).await?,
                None,
            ),
        };
        let etag = projects::resource_etag(
            &read_state.binding,
            read.method(),
            read.project(),
            args,
            &result,
            content.as_deref(),
        )?;
        tx.commit().await?;
        Ok(ResourceView { data: result, etag })
    }

    pub fn write_project_resource<'a>(
        &'a self,
        access: &'a str,
        method: &'static str,
        project: Option<&'a str>,
        args: &'a Value,
        mutation: Mutation<'a>,
    ) -> std::pin::Pin<Box<dyn Future<Output = Result<Receipt, AuthError>> + Send + 'a>> {
        Box::pin(async move {
            let audience = request_audience(access)?;
            let subject = self.authenticate(access, audience).await?;
            let command_id = mutation
                .command_id
                .parse::<crate::admission::CommandId>()?
                .to_string();
            let actor = Actor {
                principal: subject.principal,
                issuer: subject.id,
                generation: subject.generation,
                key_version: self.key_version,
                proof: None,
                command_id,
            };
            if audience == Audience::Owner {
                return self
                    .write_project_owner(access, method, project, args, mutation, actor)
                    .await;
            }
            let project = project.ok_or(Error::Unauthorized)?;
            if mutation.signature.is_some() {
                return Err(Error::InvalidInput.into());
            }
            let apply = AgentWrite {
                method,
                project: project.to_owned(),
                args: args.clone(),
                actor,
            };
            let receipt = self
                .submit_project_agent(access, project, method, args, mutation, move |db| {
                    apply.run(db)
                })
                .await?;
            self.inline_project_receipt(access, audience, Some(project), receipt)
                .await
        })
    }

    async fn write_project_owner(
        &self,
        access: &str,
        method: &'static str,
        project: Option<&str>,
        args: &Value,
        mutation: Mutation<'_>,
        actor: Actor,
    ) -> Result<Receipt, AuthError> {
        let command = OwnerCommand {
            method,
            project,
            command_id: mutation.command_id,
            admission: mutation.admission,
            signature: mutation.signature,
            args,
            legacy_digest: None,
            removal_scope: if project.is_some() {
                RemovalScope::Project
            } else {
                RemovalScope::Store
            },
            removes_content: method == "epic_delete",
        };
        let input = OwnerWrite {
            method,
            project: project.map(str::to_owned),
            args: args.clone(),
            actor,
            t3_origin: self.t3_origin().cloned(),
        };
        let prepare_work = method == "project_edit"
            && (args.get("ticket_cleanup").is_some() || args.get("work_health_settings").is_some());
        let receipt = self
            .submit_owner_with_work_fence(access, command, prepare_work, move |db, proof| {
                Box::pin(apply_owner(db, input.clone(), proof))
            })
            .await?;
        let command_id = receipt.command_id.clone();
        self.inline_project_receipt(access, Audience::Owner, project, receipt)
            .await
            .map_err(|error| Error::receipt_unavailable(&command_id, error.into()).into())
    }

    async fn submit_project_agent<F>(
        &self,
        access: &str,
        project: &str,
        method: &'static str,
        args: &Value,
        mutation: Mutation<'_>,
        mut apply: F,
    ) -> Result<Receipt, AuthError>
    where
        F: for<'db> FnMut(&'db mut sqlx::PgConnection) -> super::CommandFuture<'db> + Send,
    {
        super::validate_args(args)?;
        let (subject, scope) = self
            .subject_scope(access, Audience::Agent, Some(project))
            .await?;
        let policy = super::Policy {
            service: self,
            access,
            authority: super::Authority::Agent(Some(action(method, Permission::Write))),
            preparation: None,
        };
        let stored = crate::admission::Command {
            caller: subject.caller(),
            scope,
            method,
            wire_id: mutation.command_id,
            proof: mutation.admission,
            digest: crate::admission::CommandDigest::from_normalized(method, Some(project), args)?,
            legacy_digest: None,
            removal_scope: RemovalScope::Project,
            removes_content: method == "epic_delete",
        };
        self.store
            .submit(&stored, &policy, async move |db| apply(db).await)
            .await
            .map_err(AuthError::from)
    }

    pub async fn project_operation(&self, access: &str, id: Uuid) -> Result<Receipt, AuthError> {
        let audience = request_audience(access)?;
        let subject = self.authenticate(access, audience).await?;
        let (mut tx, _) = self.store.begin(Lane::Read).await?;
        let (project, command_id, method): (String, String, String) = sqlx::query_as(
            "SELECT project_id::text,command_id::text,method FROM checklist.operations
             WHERE id=$1 AND principal=$2 AND project_id IS NOT NULL",
        )
        .bind(id)
        .bind(&subject.principal)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
        let method = projects::operation_method(&method).ok_or(Error::NotFound)?;
        let result = async {
            let scope = Scope::Project {
                id: &project,
                grant_generation: project_generation(&mut tx, &subject, &project).await?,
            };
            tx.commit().await?;
            let authority = if audience == Audience::Owner {
                super::Authority::Owner {
                    attempt: None,
                    receipt: Some(command_id.parse()?),
                }
            } else {
                super::Authority::Agent(Some(action(method, Permission::Write)))
            };
            let policy = super::Policy {
                service: self,
                access,
                authority,
                preparation: None,
            };
            self.store.operation_get(subject.caller(), scope, id, &policy).await
        }
        .await;
        let operation = match result {
            Err(error) if audience == Audience::Owner => {
                return Err(self.owner_recovery_error(
                    access, command_id.parse()?, Some(&project), None, error.into(),
                ).await);
            }
            result => result?,
        };
        let receipt = Receipt {
            command_id: command_id.clone(),
            outcome: ReceiptOutcome::Operation(operation),
        };
        self.inline_project_receipt(access, audience, Some(&project), receipt)
            .await
            .map_err(|error| if audience == Audience::Owner {
                Error::receipt_unavailable(&command_id, error.into()).into()
            } else { error })
    }

    /// Execute one job from the operation worker lane using the exact issuer
    /// captured at admission. A worker holds a lease, never a client token.
    pub async fn run_project_operation(&self, lease: &Lease) -> Result<(), Error> {
        self.run_bound_operation(&mut lease.clone(), None).await
    }

    pub(crate) async fn run_bound_operation(
        &self, lease: &mut Lease, services: Option<&crate::production::OperationServices>,
    ) -> Result<(), Error> {
        let id = Uuid::parse_str(&lease.target_id).map_err(|_| Error::InvalidInput)?;
        let (mut tx, _) = self.store.begin(Lane::Read).await?;
        let queued: OperationBinding = sqlx::query_as(
            "SELECT o.project_id::text AS project, o.principal::text, o.command_id::text,
                    o.method, o.grant_generation::bigint,
                    r.details->'identity'->>'issuer' AS issuer,
                    r.details->'identity'->>'kind' AS kind,
                    (r.details->'identity'->>'generation')::bigint AS generation,
                    (r.details->'identity'->>'authority_epoch')::bigint AS epoch
             FROM checklist.operations o JOIN checklist.internal_receipts r
               ON r.subject_id=o.id::text AND r.id='operation-authority:'||o.id::text
                AND r.family='operation_authority' AND r.project_id=o.project_id
             WHERE o.id=$1",
        )
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
        tx.commit().await?;
        let method = projects::operation_method(&queued.method)
            .or_else(|| services.and_then(|_| crate::production::production_method(&queued.method)))
            .ok_or(Error::NotFound)?;
        let audience = match queued.kind.as_str() {
            "owner_device" => Audience::Owner,
            "agent_session" => Audience::Agent,
            _ => return Err(Error::Unauthorized),
        };
        let subject = Subject {
            audience,
            id: queued.issuer,
            principal: queued.principal,
            generation: queued.generation,
            epoch: queued.epoch,
        };
        let scope = Scope::Project {
            id: &queued.project,
            grant_generation: queued.grant_generation,
        };
        let policy = OperationWorkerPolicy {
            subject: &subject,
            method,
            action: crate::production::transfer_method(method)
                .map(crate::project_transfer::action)
                .unwrap_or_else(|| action(method, Permission::Write)),
        };
        let run = if services.is_some() && method == "media_round_delete" {
            self.store.start_resumable_operation(subject.caller(), scope, id, lease, &policy).await?
        } else {
            self.store.start_operation(subject.caller(), scope, id, lease, &policy).await?
        };
        if let Some(services) = services {
            if let Some(method) = crate::production::retention_method(method) {
                return services.retention.finish_queued(method, subject.caller(), scope, &run, lease, &policy).await;
            }
            if let Some(method) = crate::production::transfer_method(method) {
                let stages = services.stages.as_ref().ok_or(Error::Fenced)?;
                return services.transfer.finish(method, subject.caller(), scope, &run, lease, &policy, stages).await;
            }
            if method == "media_round_successor" {
                return services.decisions.finish_successor(subject.caller(), scope, &run, lease, &policy).await;
            }
            if method == "media_round_delete" {
                use crate::media_decisions::DeletionProgress;
                let mut prepared = services.decisions.prepare_deletion(subject.caller(), scope, &run).await?;
                for _ in 0..4 {
                    self.store.renew_job(lease).await?;
                    match services.decisions.advance_deletion(subject.caller(), scope, &run, lease, &policy, &mut prepared).await? {
                        DeletionProgress::Finished => return Ok(()),
                        DeletionProgress::Waiting("media_import_recovery") => {
                            if self.store.park_media_import(&queued.project, lease, &prepared.import_blockers()).await? {
                                return Ok(());
                            }
                            break;
                        }
                        DeletionProgress::Waiting(_) => break,
                        DeletionProgress::Committed => (),
                    }
                }
                return self.store.defer_job(lease).await;
            }
            if let Some(method) = crate::media_intake::Method::operation(method) {
                use crate::media_intake::{Fault, OperationInput};
                let loaded;
                let intent = match &run.intent {
                    ReceiptBody::Inline(value) => value,
                    ReceiptBody::Payload(id) => {
                        let (mut tx, _) = self.store.begin(Lane::Snapshot).await?;
                        loaded = projects::read_receipt_payload(&mut tx, *id).await?;
                        tx.commit().await?;
                        &loaded
                    }
                };
                let proof = serde_json::from_value(intent["owner_proof_id"].clone()).map_err(|_| Error::Conflict)?;
                let input = || OperationInput { method, scope, caller:subject.caller(),
                    args:&intent["args"], command_id:&queued.command_id, proof, selection:None };
                let prepared = services.intake.prepare_selected(&input()).await;
                self.store.renew_job(lease).await?;
                return self.store.finish_operation(subject.caller(), scope, &run, lease, &policy, async |db| {
                    match &prepared {
                        Ok(selection) => {
                            let mut input = input();
                            input.selection = selection.as_ref();
                            services.intake.apply_operation(db, input).await
                        }
                        Err(Fault::Rule(code, details)) => Ok(crate::admission::TransactionWork::new(Terminal::Failure {
                            code:(*code).into(), body:Some(ReceiptBody::Inline(details.clone())),
                        })),
                        Err(Fault::Auth(_)) => Err(Error::Fenced),
                    }
                }).await;
            }
        }
        let work = &run.intent;
        self.store
            .finish_operation(subject.caller(), scope, &run, lease, &policy, async |db| {
                let payload;
                let intent = match work {
                    ReceiptBody::Inline(data) => data,
                    ReceiptBody::Payload(id) => {
                        payload = projects::read_receipt_payload(db, *id).await?;
                        &payload
                    }
                };
                let proof = if audience == Audience::Owner {
                    let proof: Uuid = serde_json::from_value(intent["owner_proof_id"].clone())
                        .map_err(|_| Error::Unauthorized)?;
                    let command_id = queued.command_id.parse::<super::CommandId>()?;
                    let valid: bool = sqlx::query_scalar(
                        "SELECT EXISTS (SELECT 1 FROM checklist.owner_proofs
                     WHERE challenge_id=$1 AND device_id=$2 AND principal=$3 AND command_id=$4 AND
                           project_id=$5 AND action=$6 AND incarnation=$7)",
                    )
                    .bind(proof)
                    .bind(&subject.id)
                    .bind(&subject.principal)
                    .bind(command_id.as_uuid())
                    .bind(&queued.project)
                    .bind(method)
                    .bind(self.store.identity().incarnation)
                    .fetch_one(&mut *db)
                    .await?;
                    if !valid {
                        return Err(Error::Unauthorized);
                    }
                    Some(proof)
                } else {
                    None
                };
                let actor = Actor {
                    principal: subject.principal.clone(),
                    issuer: subject.id.clone(),
                    generation: subject.generation,
                    key_version: self.key_version,
                    proof,
                    command_id: queued.command_id.clone(),
                };
                if let Some(media) = crate::media_authoring::Method::operation(method) {
                    return self
                        .apply_media_operation(db, media, &intent["args"], scope, &subject, actor)
                        .await;
                }
                projects::execute(db, method, Some(&queued.project), &intent["args"], &actor).await
            })
            .await
    }

    async fn inline_project_receipt(
        &self,
        access: &str,
        audience: Audience,
        project: Option<&str>,
        mut receipt: Receipt,
    ) -> Result<Receipt, AuthError> {
        let body = match &mut receipt.outcome {
            ReceiptOutcome::Terminal(Terminal::Success(body))
            | ReceiptOutcome::Operation(crate::admission::Operation {
                state: OperationState::Succeeded(body),
                ..
            }) => body,
            _ => return Ok(receipt),
        };
        let ReceiptBody::Payload(payload) = *body else {
            return Ok(receipt);
        };
        let (mut tx, installation) = self.store.begin(Lane::Snapshot).await?;
        let subject = self
            .check_access(&mut tx, access, audience, installation.authority_epoch)
            .await?;
        if let Some(project) = project {
            project_generation(&mut tx, &subject, project).await?;
        }
        let authorized: Option<uuid::Uuid> = sqlx::query_scalar("SELECT payload_id FROM checklist.commands
            WHERE principal=$1 AND project_id IS NOT DISTINCT FROM $2 AND command_id=$3 AND state='succeeded'")
            .bind(&subject.principal).bind(project).bind(&receipt.command_id).fetch_optional(&mut *tx).await?.flatten();
        if authorized != Some(payload) {
            return Err(Error::ResultExpired.into());
        }
        *body = ReceiptBody::Inline(projects::read_receipt_payload(&mut tx, payload).await?);
        tx.commit().await?;
        Ok(receipt)
    }
}

#[derive(sqlx::FromRow)]
struct OperationBinding {
    project: String,
    principal: String,
    command_id: String,
    method: String,
    grant_generation: i64,
    issuer: String,
    kind: String,
    generation: i64,
    epoch: i64,
}

struct OperationWorkerPolicy<'a> {
    subject: &'a Subject,
    method: &'static str,
    action: AgentAction,
}

impl Authorize for OperationWorkerPolicy<'_> {
    async fn authorize(
        &self,
        db: &mut sqlx::PgConnection,
        _: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), Error> {
        if access
            != (Access::RunOperation {
                method: self.method,
            })
        {
            return Err(Error::Unauthorized);
        }
        if self.subject.audience == Audience::Agent {
            check_agent_project(
                db,
                self.subject,
                scope,
                self.action,
            )
            .await?;
        }
        Ok(())
    }
}

fn request_audience(access: &str) -> Result<Audience, AuthError> {
    // Token kind and scope are rechecked by authentication. Prefix only picks
    // which existing admission path verifies the token.
    if access.starts_with("owner.access.") {
        Ok(Audience::Owner)
    } else if access.starts_with("agent.access.") {
        Ok(Audience::Agent)
    } else {
        Err(AuthError::Unauthenticated)
    }
}

fn action(method: &'static str, permission: Permission) -> AgentAction {
    AgentAction {
        method,
        role: "worker",
        capability: method,
        permission,
    }
}

struct AgentWrite {
    method: &'static str,
    project: String,
    args: Value,
    actor: Actor,
}

impl AgentWrite {
    fn run<'db>(&self, db: &'db mut sqlx::PgConnection) -> super::CommandFuture<'db> {
        let Self {
            method,
            project,
            args,
            actor,
        } = self;
        let (method, project, args, actor) =
            (*method, project.clone(), args.clone(), actor.clone());
        Box::pin(async move { projects::write(db, method, Some(&project), &args, &actor).await })
    }
}

#[derive(Clone)]
struct OwnerWrite {
    method: &'static str,
    project: Option<String>,
    args: Value,
    actor: Actor,
    t3_origin: Option<checklist_domain::identity::Origin>,
}

async fn apply_owner(
    db: &mut sqlx::PgConnection,
    mut input: OwnerWrite,
    proof: super::VerifiedOwner,
) -> Result<crate::admission::TransactionWork<crate::admission::CommandOutcome>, Error> {
    input.actor.proof = Some(proof.proof_id());
    input.actor.principal = proof.principal().to_owned();
    projects::write_with_origin(
        db,
        input.method,
        input.project.as_deref(),
        &input.args,
        &input.actor,
        input.t3_origin.as_ref(),
    )
    .await
}

