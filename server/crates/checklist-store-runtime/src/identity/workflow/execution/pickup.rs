use super::*;

impl Execution {
    pub(super) async fn pickup_authority(
        &self,
        db: &mut PgConnection,
        owner: Option<&VerifiedOwner>,
        work: &mut TransactionWork<Value>,
    ) -> Result<(), ReadError> {
        let method = self.prep.method();
        if owner.is_some()
            || !matches!(
                method,
                "work_claim" | "work_takeover" | "work_checkpoint" | "work_handoff_accept"
            )
        {
            return Ok(());
        }
        let Some(task) = work.outcome["task_id"]
            .as_str()
            .or_else(|| self.prep.args()["task_id"].as_str())
            .map(str::to_owned)
        else {
            return Ok(());
        };
        add_pickup(
            db,
            self.prep.project(),
            Some(&task),
            None,
            self.subject.issuer_id(),
            work,
        )
        .await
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
    match communication::pickup(&mut pickup_tx, project, task, triage, session).await {
        Ok(pickup) => {
            pickup_tx.commit().await?;
            work.events.extend(pickup.events);
            work.wake_jobs |= pickup.wake_jobs;
        }
        // Pickup can return this before any delivery is written if the
        // current actor lacks an inbox grant or is not an eligible recipient.
        Err(ReadError::Auth(AuthError::Store(Error::Unauthorized))) => pickup_tx.rollback().await?,
        Err(error) => return Err(error),
    }
    Ok(())
}
