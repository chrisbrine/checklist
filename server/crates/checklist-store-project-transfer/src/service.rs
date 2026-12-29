//! Leased project transfer composition on the admitted primary.
use crate::{
    export, state,
    workflow::{Work, validate},
};
use checklist_domain::project_transfer::{Bundle, Method, Stage};
use checklist_store_admission::queues::Lease;
use checklist_store_admission::{
    AdmissionStore, Authorize, Caller, IssuerKind, OperationRun, ReceiptBody, Scope,
};
use checklist_store_core::{Error, Lane, Primary};
use checklist_store_projects::Fault;
use serde_json::Value;
use std::{future::Future, time::Duration};
use uuid::Uuid;
/// A deployment reader must check the exact originating issuer, project and
/// grant generation from the operation, and return only finalized verified
/// staging content. It is never given a path or client-supplied file digest.
pub trait StageReader: Sync {
    fn load(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        upload: &str,
    ) -> impl Future<Output = Result<Stage, Error>> + Send;
}

pub struct Transfer<'a> {
    pub primary: &'a Primary,
    pub admission: &'a AdmissionStore,
}
pub struct Input<'a> {
    pub method: Method,
    pub caller: Caller<'a>,
    pub scope: Scope<'a>,
    pub run: &'a OperationRun,
    pub lease: &'a Lease,
}
impl Transfer<'_> {
    /// Shared admission owns the recorded issuer, operation/lease identity and
    /// removal epoch. It rechecks those fences before publishing any result.
    pub async fn finish(
        &self,
        input: Input<'_>,
        policy: &impl Authorize,
        stages: &impl StageReader,
    ) -> Result<(), Error> {
        let Input {
            method,
            caller,
            scope,
            run,
            lease,
        } = input;
        let project = scope.project().ok_or(Error::InvalidInput)?;
        let ReceiptBody::Inline(intent) = &run.intent else {
            return Err(Error::Conflict);
        };
        let command = &intent["args"];
        if method == Method::Receipt
            || intent["method"] != method.name()
            || intent["project_id"] != project
        {
            return Err(Error::Conflict);
        }
        validate(method, project, command).map_err(|_| Error::InvalidInput)?;
        let proof: Option<Uuid> = serde_json::from_value(intent["owner_proof_id"].clone())
            .map_err(|_| Error::Conflict)?;
        if owner(caller) != proof.is_some() || method == Method::Export && proof.is_none() {
            return Err(Error::Unauthorized);
        }
        let work = Work::new(project, command, caller.principal(), proof);
        let source = load_source(method, command, caller, scope, stages).await?;
        let snapshot = match (method, &source) {
            (Method::Preview, Ok(Some(bundle))) => Some(self.prepare(&work, Some(bundle)).await?),
            (Method::Export, _) => Some(self.prepare(&work, None).await?),
            _ => None,
        };
        self.admission
            .finish_operation((caller, scope), run, lease, policy, async |db| {
                work.finish(db, method, source, snapshot).await
            })
            .await
    }

    async fn prepare(
        &self,
        work: &Work<'_>,
        bundle: Option<&Bundle>,
    ) -> Result<Result<Value, Fault>, Error> {
        let (mut db, _) = self.primary.begin(Lane::Snapshot).await?;
        let row = state::project(&mut db, work.project()).await?;
        let value = match work.check(&row) {
            Ok(()) => match bundle {
                Some(bundle) => work.preview(&mut db, &row, bundle).await,
                None => export::capture(&mut db, work.project(), &row).await,
            },
            Err(fault) => Err(fault),
        };
        db.commit().await?;
        Ok(value)
    }
}

fn owner(caller: Caller<'_>) -> bool {
    matches!(
        caller,
        Caller::Issuer {
            kind: IssuerKind::OwnerDevice | IssuerKind::BrowserReader,
            ..
        }
    )
}

async fn load_source(
    method: Method,
    command: &Value,
    caller: Caller<'_>,
    scope: Scope<'_>,
    stages: &impl StageReader,
) -> Result<Result<Option<Bundle>, &'static str>, Error> {
    Ok(if matches!(method, Method::Preview | Method::Commit) {
        let upload = command["staged_upload"]
            .as_str()
            .ok_or(Error::InvalidInput)?;
        let schema = command["source_format"]
            .as_str()
            .ok_or(Error::InvalidInput)?;
        tokio::time::timeout(Duration::from_secs(30), stages.load(caller, scope, upload))
            .await
            .map_err(|_| "IMPORT_SOURCE_TIMED_OUT")
            .and_then(|loaded| {
                loaded.map_err(|error| match error {
                    Error::Conflict => "IMPORT_PREVIEW_CHANGED",
                    Error::InvalidInput => "IMPORT_SHAPE_INVALID",
                    _ => "IMPORT_SOURCE_UNAVAILABLE",
                })
            })
            .and_then(|stage| Bundle::read(stage, schema))
            .map(Some)
    } else {
        Ok(None)
    })
}
