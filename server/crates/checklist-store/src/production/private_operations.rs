use crate::{
    Error, Store,
    admission::{
        Access, Authorize, Caller, IssuerKind, OperationRun, Scope, Terminal, TransactionWork,
    },
    base::Lane,
    identity::{AgentAction, Subject},
    queues::Lease,
};
use checklist_domain::identity::{Audience, Permission};
use sqlx::PgConnection;
use uuid::Uuid;

const PRIVATE_METHODS: &[&str] = &[
    "backup_create",
    "backup_export",
    "backup_prune_preview",
    "backup_prune",
    "backup_incomplete_preview",
    "backup_incomplete_retire",
    "restore_preview",
    "restore_create",
];

#[derive(sqlx::FromRow)]
struct Binding {
    project: Option<String>,
    grant: Option<i64>,
    method: String,
    principal: String,
    issuer: String,
    kind: String,
    generation: i64,
    epoch: i64,
}

pub struct PrivateOperation<'a> {
    store: &'a Store,
    lease: Lease,
    policy: Policy,
    project: Option<String>,
    grant: Option<i64>,
    id: Uuid,
    run: OperationRun,
}

impl Store {
    pub async fn claim_private_operation(
        &self,
        owner: Uuid,
    ) -> Result<Option<PrivateOperation<'_>>, Error> {
        let jobs = self.claim_operation_jobs(owner, PRIVATE_METHODS, 1).await?;
        let Some(lease) = jobs.into_iter().next() else {
            return Ok(None);
        };
        let id = Uuid::parse_str(&lease.target_id).map_err(|_| Error::Conflict)?;
        let (mut tx, _) = self.begin(Lane::Read).await?;
        let binding: Binding = sqlx::query_as(
            "SELECT o.project_id::text AS project,o.grant_generation::bigint AS grant,o.method,o.principal::text,
                 r.details#>>'{identity,issuer}' AS issuer,r.details#>>'{identity,kind}' AS kind,
                 (r.details#>>'{identity,generation}')::bigint AS generation,
                 (r.details#>>'{identity,authority_epoch}')::bigint AS epoch
             FROM checklist.operations o JOIN checklist.internal_receipts r
               ON r.id='operation-authority:'||o.id::text AND r.family='operation_authority'
               AND r.project_id IS NOT DISTINCT FROM o.project_id
             WHERE o.id=$1",
        ).bind(id).fetch_optional(&mut *tx).await?.ok_or(Error::NotFound)?;
        tx.commit().await?;
        let method = PRIVATE_METHODS
            .iter()
            .copied()
            .find(|&name| name == binding.method)
            .ok_or(Error::NotFound)?;
        let audience = match binding.kind.as_str() {
            "owner_device" => Audience::Owner,
            "agent_session" => Audience::Agent,
            _ => return Err(Error::Unauthorized),
        };
        let policy = Policy {
            method,
            subject: Subject {
                audience,
                id: binding.issuer,
                principal: binding.principal,
                generation: binding.generation,
                epoch: binding.epoch,
            },
        };
        let scope = scope(binding.project.as_deref(), binding.grant)?;
        let run = match self
            .start_resumable_operation(caller(&policy.subject), scope, id, &lease, &policy)
            .await
        {
            Err(Error::EffectRequiresReconciliation) if is_restore(method) => {
                self.reconcile_private_restore_holds().await?;
                return Ok(None);
            }
            result => result?,
        };
        Ok(Some(PrivateOperation {
            store: self,
            lease,
            policy,
            project: binding.project,
            grant: binding.grant,
            id,
            run,
        }))
    }
}

impl PrivateOperation<'_> {
    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn method(&self) -> &'static str {
        self.policy.method
    }

    pub fn intent(&self) -> &crate::admission::ReceiptBody {
        &self.run.intent
    }

    pub fn project(&self) -> Option<&str> {
        self.project.as_deref()
    }

    pub async fn renew(&mut self) -> Result<(), Error> {
        self.store.renew_job(&mut self.lease).await
    }

    pub async fn yield_work(&self) -> Result<(), Error> {
        self.store.defer_job(&self.lease).await
    }

    pub async fn begin_restore(
        &self,
    ) -> Result<Result<crate::backup_records::RestoreSelection, Terminal>, Error> {
        self.stage(async |db| {
            crate::backup_records::begin_restore(db, &self.run, &self.lease).await
        })
        .await
    }

    pub async fn finish_restore(
        &self,
        result: Result<crate::backup_records::VerifiedRestore, Terminal>,
    ) -> Result<(), Error> {
        self.finish(async |db| match result {
            Ok(verified) => {
                crate::backup_records::finish_restore(db, &self.run, &self.lease, &verified).await
            }
            Err(refusal) => Ok(TransactionWork::new(refusal)),
        })
        .await?;
        let (mut tx, _) = self.store.begin(Lane::Write).await?;
        crate::backup_records::release_restore_hold(&mut tx, self.id).await?;
        tx.commit().await?;
        Ok(())
    }

    pub async fn stage<T>(
        &self,
        apply: impl for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.store
            .stage_running_operation(
                caller(&self.policy.subject),
                scope(self.project.as_deref(), self.grant)?,
                &self.run,
                &self.lease,
                &self.policy,
                apply,
            )
            .await
    }

    pub async fn finish<F>(&self, apply: F) -> Result<(), Error>
    where
        F: for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<TransactionWork<Terminal>, Error>,
    {
        self.store
            .finish_operation(
                caller(&self.policy.subject),
                scope(self.project.as_deref(), self.grant)?,
                &self.run,
                &self.lease,
                &self.policy,
                apply,
            )
            .await
    }
}

impl Store {
    /// Run only in the private lane, when no earlier restore writer can still
    /// use these sources. An interrupted target remains isolated from ingress.
    pub async fn reconcile_private_restore_holds(&self) -> Result<(), Error> {
        let (mut tx, _) = self.begin(Lane::Write).await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT o.id FROM checklist.storage_holds h JOIN checklist.operations o
             ON h.id='restore:' || o.id::text
             WHERE h.kind='restore_backup' AND h.state='active'
              AND o.method IN ('restore_preview','restore_create') AND o.state IN ('succeeded','failed')
             ORDER BY h.id LIMIT 16",
        )
        .fetch_all(&mut *tx)
        .await?;
        for id in ids {
            crate::backup_records::release_restore_hold(&mut tx, id).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn backup_retention_step<T>(
        &self,
        lease: &Lease,
        apply: impl for<'db> AsyncFnOnce(&'db mut PgConnection) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let (mut db, _) = self.begin(Lane::Write).await?;
        let job = crate::queues::lock_lease(&mut db, self.identity(), lease).await?;
        if job.kind != crate::backup_records::RETENTION_JOB_KIND || job.project_id.is_some() {
            return Err(Error::LeaseLost);
        }
        let result = apply(&mut db).await?;
        crate::queues::require_live_lease(&mut db, lease).await?;
        db.commit().await?;
        Ok(result)
    }

    pub async fn finish_backup_retention(
        &self,
        lease: &Lease,
        data: serde_json::Value,
    ) -> Result<(), Error> {
        let (mut db, _) = self.begin(Lane::Write).await?;
        let job = crate::queues::lock_lease(&mut db, self.identity(), lease).await?;
        if job.kind != crate::backup_records::RETENTION_JOB_KIND || job.project_id.is_some() {
            return Err(Error::LeaseLost);
        }
        let mut payload = data;
        payload["origin"] = serde_json::json!(crate::backup_records::RETENTION_JOB_KIND);
        payload["trigger_operation_id"] = serde_json::json!(job.target_id);
        let event = crate::events::EventDraft {
            id: Uuid::new_v4(),
            project_id: None,
            entity_id: None,
            actor: "system:backup_retention".into(),
            kind: "backup_pruned".into(),
            entity_kind: Some("backup".into()),
            entity_revision: None,
            visibility: "owner".into(),
            visibility_key: None,
            owner_proof_id: None,
            payload,
        };
        crate::queues::finish_lease(&mut db, lease).await?;
        crate::events::finish_transaction(db, vec![event], false).await
    }
}

fn is_restore(method: &str) -> bool {
    matches!(method, "restore_preview" | "restore_create")
}

fn scope(project: Option<&str>, grant: Option<i64>) -> Result<Scope<'_>, Error> {
    match (project, grant) {
        (Some(id), Some(grant_generation)) => Ok(Scope::Project {
            id,
            grant_generation,
        }),
        (None, None) => Ok(Scope::Installation),
        _ => Err(Error::Conflict),
    }
}

fn caller(subject: &Subject) -> Caller<'_> {
    Caller::Issuer {
        id: &subject.id,
        principal: &subject.principal,
        generation: subject.generation,
        authority_epoch: subject.epoch,
        kind: if subject.audience == Audience::Owner {
            IssuerKind::OwnerDevice
        } else {
            IssuerKind::AgentSession
        },
    }
}

struct Policy {
    method: &'static str,
    subject: Subject,
}

impl Authorize for Policy {
    async fn authorize(
        &self,
        db: &mut PgConnection,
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
            crate::identity::require_worker_action(
                db,
                &self.subject,
                scope,
                AgentAction {
                    method: self.method,
                    capability: self.method,
                    role: "worker",
                    permission: Permission::Write,
                },
            )
            .await?;
            crate::backup_records::require_worker_storage_policy(
                db,
                scope.project().ok_or(Error::Unauthorized)?,
            )
            .await?;
        }
        Ok(())
    }
}
