use super::{Error, EventDraft, Fault, authorize};
use checklist_store_media_decisions as engine;
use engine::{Method, ReworkWrite};
use serde_json::Value;
use sqlx::PgConnection;

pub struct DecisionWriters<'a, T, R> {
    pub tasks: &'a T,
    pub results: Option<&'a R>,
}

pub async fn apply_decision_command<T: engine::TaskCreation, R: engine::ResultMessage>(
    db: &mut PgConnection,
    write: ReworkWrite<'_>,
    command_id: &str,
    writers: DecisionWriters<'_, T, R>,
    events: &mut Vec<EventDraft>,
) -> Result<Value, Fault> {
    let ReworkWrite {
        project,
        method,
        args,
        auth,
    } = write;
    authorize(db, auth, method, project, command_id).await?;
    match method {
        Method::BulkPrepare => engine::prepare_bulk(db, project, args, auth, command_id).await,
        Method::BulkApply => engine::apply_bulk(db, project, args, auth, command_id).await,
        Method::Decide
        | Method::Suggest
        | Method::AdoptSuggestion
        | Method::Withdraw
        | Method::DismissSuggestion => {
            engine::apply_decision(db, project, method, args, auth).await
        }
        Method::FollowUp | Method::ReworkCreate | Method::RoundFinish => {
            engine::apply_rework(
                db,
                ReworkWrite {
                    project,
                    method,
                    args,
                    auth,
                },
                writers.tasks,
                events,
            )
            .await
        }
        Method::RoundSendResult => {
            let results = writers.results.ok_or(Error::Unauthorized)?;
            // Keep the message writer's future out of ordinary decision frames.
            Box::pin(engine::send_results(db, project, args, results, events)).await
        }
        Method::ContextApprove | Method::ContextReconcile => {
            engine::apply_context(db, project, method, args, auth).await
        }
        _ => Err(Fault::rule("INVALID_INPUT")),
    }
}
