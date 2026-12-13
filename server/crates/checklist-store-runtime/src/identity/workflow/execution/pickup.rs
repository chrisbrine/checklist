use super::*;
use sqlx::Acquire;

impl Execution {
    pub(super) async fn pickup_authority(
        &self,
        db: &mut PgConnection,
        owner: Option<&VerifiedOwner>,
        work: &mut TransactionWork<Value>,
    ) -> Result<(), ReadError> {
        if owner.is_some()
            || !matches!(
                self.prep.method(),
                "work_claim" | "work_takeover" | "work_checkpoint" | "work_handoff_accept"
            )
        {
            return Ok(());
        }
        let task = work.outcome["task_id"]
            .as_str()
            .or_else(|| self.prep.args()["task_id"].as_str())
            .map(str::to_owned);
        if let Some(task) = task {
            add_pickup(
                db,
                self.prep.project(),
                Some(&task),
                None,
                self.subject.issuer_id(),
                work,
            )
            .await?;
        }
        Ok(())
    }
    pub(super) async fn pickup_triage(
        &self,
        db: &mut PgConnection,
        owner: Option<&VerifiedOwner>,
        result: &mut TransactionWork<Value>,
    ) -> Result<(), ReadError> {
        let project = self.prep.project();
        let method = self.prep.method();
        let args = self.prep.args();
        if method == "triage_orchestrate"
            && owner.is_none()
            && matches!(
                args["action"].as_str(),
                Some("start" | "takeover" | "resume" | "checkpoint")
            )
            && let Some(triage) = result.outcome["id"].as_str()
        {
            let triage = triage.to_owned();
            add_pickup(
                db,
                project,
                None,
                Some(&triage),
                self.subject.issuer_id(),
                result,
            )
            .await?;
        }
        Ok(())
    }
}

async fn add_pickup(
    db: &mut PgConnection,
    project: &str,
    task: Option<&str>,
    triage: Option<&str>,
    session: &str,
    work: &mut TransactionWork<Value>,
) -> Result<(), ReadError> {
    let mut pickup_tx = db.begin().await?;
    let pickup = match communication::pickup(&mut pickup_tx, project, task, triage, session).await {
        Ok(pickup) => pickup,
        // A session without an eligible inbox can still checkpoint its work.
        Err(ReadError::Auth(AuthError::Store(Error::Unauthorized))) => {
            pickup_tx.rollback().await?;
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    pickup_tx.commit().await?;
    work.events.extend(pickup.events);
    work.wake_jobs |= pickup.wake_jobs;
    if triage.is_some()
        && let Value::Object(receipts) = pickup.outcome
    {
        work.outcome
            .as_object_mut()
            .ok_or(Error::Conflict)?
            .extend(receipts);
    }
    Ok(())
}
