use super::*;
use sqlx::Connection;

/// Runs up to three Epic deletion attempts in savepoints. An attempt that spent its proof
/// budget proved nothing; its rollback releases the reference fence and the proof repeats.
pub(super) async fn execute(
    db: &mut PgConnection,
    pid: Option<&str>,
    args: &Value,
    effects: &mut Effects<'_>,
) -> CommandResult {
    for _ in 0..3 {
        effects.events.clear();
        let mut savepoint = db.begin().await?;
        let result = apply_with_origin(&mut savepoint, "epic_delete", pid, args, effects).await;
        match &result {
            Ok(_) => savepoint.commit().await?,
            Err(_) => savepoint.rollback().await?,
        }
        if !epics::proof_budget_spent(&result) {
            return result;
        }
    }
    Err(Fault::code("EPIC_HISTORY_UNPROVEN"))
}
