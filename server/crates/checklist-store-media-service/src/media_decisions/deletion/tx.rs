use super::*;

pub(super) async fn build_deletion_plan(
    db: &mut PgConnection,
    (caller, scope, project): (Caller<'_>, Scope<'_>, &str),
    (auth, args, command_id): (&Admission, &Value, &str),
    receipts: &mut ReceiptScan,
) -> Result<PreparedDeletionPlan, Fault> {
    if live_scope(db, caller, project).await? != scope {
        return Err(Fault::rule("FORBIDDEN"));
    }
    authorize(db, auth, Method::RoundDelete, project, command_id).await?;
    let own = (auth.principal.as_str(), command_id);
    engine::prepare_deletion(db, project, args, own, receipts).await
}

pub(super) async fn finalize_deletion_tx(
    db: &mut PgConnection,
    context: &DeletionContext<'_>,
    plan: &PreparedDeletionPlan,
    terminal_result: &Result<Option<String>, Fault>,
) -> Result<Value, Fault> {
    let journal = match terminal_result {
        Ok(journal) => journal.clone(),
        Err(Fault::Rule(code, details)) => return Err(Fault::Rule(code, details.clone())),
        Err(Fault::Auth(_)) => return Err(Error::Conflict.into()),
    };
    engine::lock_deletion_graph(db, context.project).await?;
    authorize(db, context.auth, Method::RoundDelete, context.project, context.command).await?;
    engine::finalize_deletion(db, context, plan, journal).await
}

pub(super) async fn apply_successor_tx(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    command: &str,
    auth: &Admission,
) -> Result<Value, Fault> {
    sqlx::query("SELECT singleton FROM checklist.epic_reference_fence WHERE singleton FOR SHARE")
        .fetch_one(&mut *db)
        .await?;
    checklist_store_core::lock_project_work(db, project).await?;
    authorize(db, auth, Method::RoundSuccessor, project, command).await?;
    engine::apply_successor(db, project, args, auth).await
}

pub(super) enum StepCompletion {
    Progress(DeletionProgress),
    Refresh,
    Expired,
    Terminal(Result<Option<String>, Fault>),
}

async fn commit_leased_step(
    mut db: sqlx::Transaction<'static, sqlx::Postgres>,
    lease: &Lease,
    semantic: bool,
    completion: StepCompletion,
) -> Result<StepCompletion, Error> {
    require_live_lease(&mut db, lease).await?;
    if semantic {
        checklist_store_core::mark_semantic(&mut db).await?;
    }
    db.commit().await?;
    Ok(completion)
}

pub(super) async fn finish_step(
    db: sqlx::Transaction<'static, sqlx::Postgres>,
    lease: &Lease,
    step: Result<DeletionStep, Fault>,
) -> Result<StepCompletion, Error> {
    match step {
        Ok(DeletionStep::Committed) => {
            commit_leased_step(db, lease, true, StepCompletion::Progress(DeletionProgress::Committed)).await
        }
        Ok(DeletionStep::Ready(receipt)) => {
            commit_leased_step(db, lease, false, StepCompletion::Terminal(Ok(receipt))).await
        }
        Ok(DeletionStep::Refresh) => {
            db.rollback().await?;
            Ok(StepCompletion::Refresh)
        }
        Ok(DeletionStep::Waiting(reason)) => {
            db.rollback().await?;
            Ok(StepCompletion::Progress(DeletionProgress::Waiting(reason)))
        }
        Err(error) => {
            db.rollback().await?;
            Ok(StepCompletion::Terminal(Err(error)))
        }
    }
}
