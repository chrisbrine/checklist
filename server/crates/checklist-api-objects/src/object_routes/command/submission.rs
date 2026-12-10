use super::{Caller, Failure, Intent, interrupted::InterruptedUpload};
use checklist_object_operations::{
    backend::Maintenance,
    versions::{Issuer, Kind, Objects},
};
use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork};
use checklist_store_core::Error;
use checklist_store_runtime::identity::{IdentityService, Mutation};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::sync::Arc;

pub(super) struct Submission<'a> {
    pub(super) caller: &'a Caller<'a>,
    pub(super) identity: &'a IdentityService,
    pub(super) objects: &'a Arc<Objects>,
    pub(super) project: &'a str,
    pub(super) intent: &'a Intent,
    pub(super) args: &'a Value,
    pub(super) mutation: Mutation<'a>,
    pub(super) proof_digest: Option<String>,
    pub(super) maintenance: Option<&'a Maintenance>,
}

impl Submission<'_> {
    pub(super) async fn observe_interrupted(
        &self,
        issuer: &Issuer<'_>,
    ) -> Option<InterruptedUpload> {
        let Intent::Reserve(args) = self.intent else {
            return None;
        };
        if args.kind != Kind::SourceCapture
            || args.object_series_id.is_some()
            || args.size > args.kind.max_bytes()
        {
            return None;
        }
        let maintenance = self.maintenance?;
        let (db, _) = self
            .identity
            .authenticate_transaction(self.caller.access, self.caller.subject.audience())
            .await
            .ok()?;
        InterruptedUpload::inspect(maintenance, db, self.project, issuer, args)
            .await
            .ok()
            .flatten()
    }

    pub(super) async fn observe_missing(
        &self,
        issuer: &Issuer<'_>,
    ) -> Result<Option<super::super::missing::Inspected>, Failure> {
        let Intent::Settle(selector, _) = self.intent else {
            return Ok(None);
        };
        super::super::missing::observe(
            self.identity,
            self.objects,
            self.caller,
            issuer,
            self.project,
            selector,
        )
        .await
        .map(Some)
    }
}

pub(super) async fn resolve_object_task_id(
    db: &mut PgConnection,
    project: &str,
    intent: &mut Intent,
) -> Result<Result<(), TransactionWork<CommandOutcome>>, Error> {
    let slot = match intent {
        Intent::Reserve(args) => args.task_id.as_mut(),
        Intent::Add(_, add) => Some(&mut add.task_id),
        _ => None,
    };
    let Some(task_id) = slot else {
        return Ok(Ok(()));
    };
    match crate::ticket_key::resolve_ticket_id(db, project, task_id).await? {
        Ok(id) => {
            *task_id = id;
            Ok(Ok(()))
        }
        Err((code, status)) => Ok(Err(TransactionWork::new(CommandOutcome::Complete(
            Terminal::Failure {
                code: code.into(),
                body: Some(ReceiptBody::Inline(json!({
                    "status": status,
                    "details": {"field": "task_id"}
                }))),
            },
        )))),
    }
}
