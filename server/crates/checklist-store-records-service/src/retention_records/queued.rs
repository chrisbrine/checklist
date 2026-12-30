use checklist_domain::retention_records::Method;
use checklist_store_admission::queues::Lease;
use checklist_store_admission::{
    AdmissionStore, Authorize, Caller, IssuerKind, OperationRun, ReceiptBody, Scope,
};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_retention::retention_records::{
    failure, lock_plan_inputs,
    queued::{Ingress, Work, terminal},
};
use uuid::Uuid;
pub struct Queued<'a> {
    pub primary: &'a Primary,
    pub admission: &'a AdmissionStore,
}
impl Queued<'_> {
    pub async fn finish_queued(
        &self,
        method: Method,
        authority: (Caller<'_>, Scope<'_>),
        run: &OperationRun,
        lease: &Lease,
        policy: &impl Authorize,
    ) -> Result<(), Error> {
        let (caller, scope) = authority;
        let project = scope.project().ok_or(Error::InvalidInput)?;
        let ReceiptBody::Inline(intent) = &run.intent else {
            return Err(Error::InvalidInput);
        };
        if !method.queued() || intent["method"] != method.name() || intent["project_id"] != project
        {
            return Err(Error::Conflict);
        }
        let args = &intent["args"];
        let command_id = intent["command_id"].as_str().ok_or(Error::InvalidInput)?;
        let proof = intent["owner_proof_id"]
            .as_str()
            .map(str::parse::<Uuid>)
            .transpose()
            .map_err(|_| Error::InvalidInput)?;
        let work = Work {
            ingress: Ingress {
                project,
                method,
                args,
                command_id,
            },
            actor: caller.principal().into(),
            proof,
        };
        let prescan = self.prescan(&work).await?;
        finish_queued_work(
            self,
            (caller, scope),
            (run, lease, policy),
            &work,
            prescan.as_ref(),
        )
        .await
    }

    async fn prescan(
        &self,
        work: &Work<'_>,
    ) -> Result<Option<checklist_store_retention::retention_records::queued::QueuedPrescan>, Error>
    {
        let (mut snap, _) = self.primary.begin(Lane::Snapshot).await?;
        let prescan = work.prescan_queued(&mut snap).await?;
        snap.commit().await?;
        Ok(prescan)
    }
}

async fn finish_queued_work(
    queued: &Queued<'_>,
    (caller, scope): (Caller<'_>, Scope<'_>),
    (run, lease, policy): (&OperationRun, &Lease, &impl Authorize),
    work: &Work<'_>,
    prescan: Option<&checklist_store_retention::retention_records::queued::QueuedPrescan>,
) -> Result<(), Error> {
    let project = work.ingress.project;
    let method = work.ingress.method;
    let incarnation = queued.primary.identity().incarnation;
    queued
        .admission
        .finish_operation((caller, scope), run, lease, policy, async |db| {
            // Publication already holds the removal fences for this operation.
            // Build and apply the current plan under the corpus and work fences.
            if !lock_plan_inputs(db, project).await? {
                let code = plan_conflict(method);
                return terminal(Err(failure(code)));
            }
            let owner = matches!(
                caller,
                Caller::Issuer {
                    kind: IssuerKind::OwnerDevice | IssuerKind::BrowserReader,
                    ..
                }
            );
            work.apply_queued(db, owner, incarnation, prescan).await
        })
        .await
}

fn plan_conflict(method: Method) -> &'static str {
    if method.owner_only() {
        "PURGE_PREVIEW_STALE"
    } else {
        "CLEANUP_CONCURRENT_WRITE"
    }
}
