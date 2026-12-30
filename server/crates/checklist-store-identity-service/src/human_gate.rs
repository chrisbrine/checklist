//! Bridges `checklist-store-communication-service::HumanGate` to review mutations (CL-1016).

use checklist_store_admission::TransactionWork;
use checklist_store_communication_service::communication::{HumanAnswerInput, HumanGate};
use checklist_store_projects::ReadError;
use checklist_store_review_mutations::review::{
    Archives, HumanAnswerContext, apply_human_answer_with_context, bind_human_gate_with_archives,
    cancel_human_gate,
};
use futures_util::future::BoxFuture;
use serde_json::Value;
use sqlx::PgConnection;

pub struct ReviewHumanGate<'a>(pub &'a Archives);

impl HumanGate for ReviewHumanGate<'_> {
    fn bind<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project: &'a str,
        request: &'a str,
        review: &'a str,
    ) -> BoxFuture<'a, Result<(), ReadError>> {
        Box::pin(bind_human_gate_with_archives(
            db, project, request, review, self.0,
        ))
    }

    fn cancel<'a>(
        &'a self,
        db: &'a mut PgConnection,
        project: &'a str,
        request: &'a str,
    ) -> BoxFuture<'a, Result<(), ReadError>> {
        Box::pin(cancel_human_gate(db, project, request))
    }

    fn apply_answer<'a>(
        &'a self,
        db: &'a mut PgConnection,
        input: HumanAnswerInput<'a>,
    ) -> BoxFuture<'a, Result<TransactionWork<Value>, ReadError>> {
        let archives = self.0;
        Box::pin(apply_human_answer_with_context(
            db,
            input.project,
            input.request,
            input.response,
            input.owner,
            HumanAnswerContext {
                store: input.store,
                args: input.args,
                archives,
            },
        ))
    }
}
