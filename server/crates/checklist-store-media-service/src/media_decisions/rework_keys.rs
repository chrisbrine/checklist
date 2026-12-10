use super::{access_effects as effects, terminal};
use checklist_store_admission::{CommandOutcome, TransactionWork};
use checklist_store_core::Error;
use checklist_store_identity_access::VerifiedOwner;
use checklist_store_media_authoring::Admission;
use checklist_store_media_decisions::{Method, ReworkWrite};
use checklist_store_project_service::projects::ProjectHooks;
use serde_json::Value;
use sqlx::PgConnection;

pub(super) async fn apply_rework(
    db: &mut PgConnection,
    (project, method, args, command_id): (&str, Method, &Value, &str),
    (owner, auth, hooks): (Option<&VerifiedOwner>, &Admission, &'static dyn ProjectHooks),
) -> Result<TransactionWork<CommandOutcome>, Error> {
    sqlx::query("SELECT singleton FROM checklist.epic_reference_fence WHERE singleton FOR SHARE")
        .fetch_one(&mut *db)
        .await?;
    checklist_store_core::lock_project_work(db, project).await?;
    let mut events = Vec::new();
    let (resolved, applied) = match checklist_store_projects::keys::resolve_args(db, project, args).await {
        Ok(resolved) => {
            let write = ReworkWrite { project, method, args: &resolved, auth };
            let res = effects::apply_decision_command(db, write, command_id, owner, hooks, &mut events).await;
            (resolved, res)
        }
        Err(fault) => (args.clone(), Err(fault.into())),
    };
    let mut tx = terminal(db, method, project, &resolved, auth, applied).await?;
    tx.events.splice(0..0, events);
    Ok(TransactionWork {
        outcome: CommandOutcome::Complete(tx.outcome),
        events: tx.events,
        protected_refcount: tx.protected_refcount,
        wake_jobs: tx.wake_jobs,
    })
}
