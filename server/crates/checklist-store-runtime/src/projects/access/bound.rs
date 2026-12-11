use super::*;
use checklist_store_project_access::{OperationWorkerPolicy, operation_binding};

mod icon;

impl IdentityService {
    pub(crate) async fn run_bound_operation(
        &self,
        lease: &mut Lease,
        services: Option<&crate::production::OperationServices>,
    ) -> Result<(), Error> {
        let id = Uuid::parse_str(&lease.target_id).map_err(|_| Error::InvalidInput)?;
        let queued = operation_binding(&self.store.primary, id).await?;
        let method = projects::operation_method(&queued.method)
            .or_else(|| services.and_then(|_| crate::production::production_method(&queued.method)))
            .ok_or(Error::NotFound)?;
        let audience = match queued.kind.as_str() {
            "owner_device" => Audience::Owner,
            "agent_session" => Audience::Agent,
            _ => return Err(Error::Unauthorized),
        };
        let subject = Subject::from_credential(checklist_store_identity::CredentialIdentity {
            audience,
            id: queued.issuer,
            principal: queued.principal,
            generation: queued.generation,
            epoch: queued.epoch,
        })?;
        let scope = Scope::Project {
            id: &queued.project,
            grant_generation: queued.grant_generation,
        };
        let policy = OperationWorkerPolicy {
            subject: &subject,
            project: &queued.project,
            method,
            action: crate::production::transfer_method(method)
                .map(crate::project_transfer::action)
                .unwrap_or_else(|| action(method, Permission::Write)),
        };
        let run = if services.is_some() && method == "media_round_delete" {
            self.store
                .start_resumable_operation(subject.caller(), scope, id, lease, &policy)
                .await?
        } else {
            self.store
                .start_operation(subject.caller(), scope, id, lease, &policy)
                .await?
        };
        let bound = BoundOperation {
            service: self,
            subject: &subject,
            scope,
            run: &run,
            policy: &policy,
            method,
            project: &queued.project,
            command_id: &queued.command_id,
        };
        bound.run(services, lease).await
    }
}

struct BoundOperation<'a> {
    service: &'a IdentityService,
    subject: &'a Subject,
    scope: Scope<'a>,
    run: &'a crate::admission::OperationRun,
    policy: &'a OperationWorkerPolicy<'a>,
    method: &'static str,
    project: &'a str,
    command_id: &'a str,
}
impl BoundOperation<'_> {
    async fn run(
        &self,
        services: Option<&crate::production::OperationServices>,
        lease: &mut Lease,
    ) -> Result<(), Error> {
        if self.method == "project_icon_import" {
            return self
                .import_icon(
                    services.and_then(|services| services.stages.as_ref()),
                    lease,
                )
                .await;
        }
        if let Some(services) = services
            && self.dispatch(services, lease).await?
        {
            return Ok(());
        }
        self.finish(lease).await
    }
    async fn dispatch(
        &self,
        services: &crate::production::OperationServices,
        lease: &mut Lease,
    ) -> Result<bool, Error> {
        let (subject, scope, run, policy, method) =
            (self.subject, self.scope, self.run, self.policy, self.method);
        if let Some(method) = crate::production::retention_method(method) {
            return services
                .retention
                .finish_queued(method, (subject.caller(), scope), run, lease, policy)
                .await
                .map(|()| true);
        }
        if let Some(method) = crate::production::transfer_method(method) {
            let stages = services.stages.as_ref().ok_or(Error::Fenced)?;
            return services
                .transfer
                .finish(
                    crate::project_transfer::Input {
                        method,
                        caller: subject.caller(),
                        scope,
                        run,
                        lease,
                    },
                    policy,
                    stages,
                )
                .await
                .map(|()| true);
        }
        if method == "media_round_successor" {
            return services
                .decisions
                .finish_successor(subject.caller(), scope, run, lease, policy)
                .await
                .map(|()| true);
        }
        if method == "media_round_delete" {
            return self.delete(services, lease).await.map(|()| true);
        }
        if let Some(method) = crate::media_intake::Method::operation(method) {
            return self.intake(services, lease, method).await.map(|()| true);
        }
        Ok(false)
    }
    async fn delete(
        &self,
        services: &crate::production::OperationServices,
        lease: &mut Lease,
    ) -> Result<(), Error> {
        let (subject, scope, run, policy) = (self.subject, self.scope, self.run, self.policy);

        use crate::media_decisions::{DeletionProgress, DeletionRun};
        let mut prepared = services
            .decisions
            .prepare_deletion(subject.caller(), scope, run)
            .await?;
        for _ in 0..4 {
            self.service.store.renew_job(lease).await?;
            match services
                .decisions
                .advance_deletion(
                    DeletionRun {
                        caller: subject.caller(),
                        scope,
                        run,
                        lease,
                        policy,
                    },
                    &mut prepared,
                )
                .await?
            {
                DeletionProgress::Finished => return Ok(()),
                DeletionProgress::Waiting("media_import_recovery")
                    if self
                        .service
                        .store
                        .park_media_import(self.project, lease, &prepared.import_blockers())
                        .await? =>
                {
                    return Ok(());
                }
                DeletionProgress::Waiting(_) => break,
                DeletionProgress::Committed => (),
            }
        }
        self.service.store.defer_job(lease).await
    }
    async fn intake(
        &self,
        services: &crate::production::OperationServices,
        lease: &mut Lease,
        method: crate::media_intake::Method,
    ) -> Result<(), Error> {
        let (subject, scope, run, policy) = (self.subject, self.scope, self.run, self.policy);

        use crate::media_intake::{Fault, OperationInput};
        let loaded;
        let intent = match &run.intent {
            ReceiptBody::Inline(value) => value,
            ReceiptBody::Payload(id) => {
                let (mut tx, _) = self.service.store.begin(Lane::Snapshot).await?;
                loaded = projects::read_receipt_payload(&mut tx, *id).await?;
                tx.commit().await?;
                &loaded
            }
        };
        let proof = serde_json::from_value(intent["owner_proof_id"].clone())
            .map_err(|_| Error::Conflict)?;
        let input = || OperationInput {
            method,
            scope,
            caller: subject.caller(),
            args: &intent["args"],
            command_id: self.command_id,
            proof,
            selection: None,
        };
        let prepared = services.intake.prepare_selected(&input()).await;
        self.service.store.renew_job(lease).await?;
        self.service
            .store
            .finish_operation((subject.caller(), scope), run, lease, policy, async |db| {
                match &prepared {
                    Ok(selection) => {
                        let mut input = input();
                        input.selection = selection.as_ref();
                        services.intake.apply_operation(db, input).await
                    }
                    Err(Fault::Rule(code, details)) => {
                        Ok(crate::admission::TransactionWork::new(Terminal::Failure {
                            code: (*code).into(),
                            body: Some(ReceiptBody::Inline(details.clone())),
                        }))
                    }
                    Err(Fault::Auth(_)) => Err(Error::Fenced),
                }
            })
            .await
    }
    async fn finish(&self, lease: &mut Lease) -> Result<(), Error> {
        let (subject, scope, run, policy, method) =
            (self.subject, self.scope, self.run, self.policy, self.method);
        let work = &run.intent;
        self.service
            .store
            .finish_operation((subject.caller(), scope), run, lease, policy, async |db| {
                let payload;
                let intent = match work {
                    ReceiptBody::Inline(data) => data,
                    ReceiptBody::Payload(id) => {
                        payload = projects::read_receipt_payload(db, *id).await?;
                        &payload
                    }
                };
                let actor = self.actor(db, intent).await?;
                if let Some(media) = crate::media_authoring::Method::operation(method) {
                    return self
                        .service
                        .apply_media_operation(db, (media, &intent["args"]), scope, subject, actor)
                        .await;
                }
                projects::execute(db, method, Some(self.project), &intent["args"], &actor).await
            })
            .await
    }
    async fn actor(&self, db: &mut sqlx::PgConnection, intent: &Value) -> Result<Actor, Error> {
        Ok(Actor {
            principal: self.subject.principal().to_owned(),
            issuer: self.subject.issuer_id().to_owned(),
            generation: self.subject.generation(),
            key_version: self.service.key_version,
            proof: self.owner_proof(db, intent).await?,
            command_id: self.command_id.to_owned(),
        })
    }
    async fn owner_proof(
        &self,
        db: &mut sqlx::PgConnection,
        intent: &Value,
    ) -> Result<Option<Uuid>, Error> {
        let (subject, method) = (self.subject, self.method);
        let proof = if self.subject.audience() == Audience::Owner {
            let proof: Uuid = serde_json::from_value(intent["owner_proof_id"].clone())
                .map_err(|_| Error::Unauthorized)?;
            let command_id = self.command_id.parse::<crate::admission::CommandId>()?;
            let valid: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM checklist.owner_proofs
                     WHERE challenge_id=$1 AND device_id=$2 AND principal=$3 AND command_id=$4 AND
                           project_id=$5 AND action=$6 AND incarnation=$7)",
            )
            .bind(proof)
            .bind(subject.issuer_id())
            .bind(subject.principal())
            .bind(command_id.as_uuid())
            .bind(self.project)
            .bind(method)
            .bind(self.service.store.identity().incarnation)
            .fetch_one(&mut *db)
            .await?;
            if !valid {
                return Err(Error::Unauthorized);
            }
            Some(proof)
        } else {
            None
        };

        Ok(proof)
    }
}
