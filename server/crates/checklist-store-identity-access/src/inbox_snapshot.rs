use super::*;
use checklist_store_communication::messages::{carry_generation, carry_pending};
use checklist_store_core::{lock_project_work, mark_semantic};
use checklist_store_events::finish_transaction;

pub struct InboxSnapshot {
    pub tx: Transaction<'static, Postgres>,
    pub caller: Subject,
    pub carry_deferred: bool,
}

impl IdentityService {
    /// Advance at most one batch for the authenticated caller before opening
    /// the read snapshot. Read-only installations still serve existing copies.
    /// With `wait` false, a held writer fence refuses at once (55P03).
    pub async fn inbox_snapshot(
        &self,
        access: &str,
        audience: Audience,
        project: Option<&str>,
        wait: bool,
    ) -> Result<InboxSnapshot, AuthError> {
        let (mut tx, installation) = self.primary.begin_with(Lane::Snapshot, wait).await?;
        let caller = self
            .check_access(&mut tx, access, audience, installation.authority_epoch)
            .await?;
        let project = if audience == Audience::Agent && installation.writable {
            carry_pending(&mut tx, caller.issuer_id(), caller.generation(), project).await?
        } else {
            None
        };
        let Some(project) = project else {
            return Ok(InboxSnapshot {
                tx,
                caller,
                carry_deferred: false,
            });
        };
        tx.commit().await.map_err(Error::from)?;
        let carry_deferred = match self.continue_carry(access, &project).await {
            Ok(()) => false,
            Err(AuthError::Store(error)) if error.sqlstate() == Some("55P03") => true,
            Err(error) => return Err(error),
        };
        // Recheck the bearer and current generation after the write attempt.
        let (tx, caller) = self.scoped_snapshot(access, audience).await?;
        Ok(InboxSnapshot {
            tx,
            caller,
            carry_deferred,
        })
    }

    async fn continue_carry(&self, access: &str, project: &str) -> Result<(), AuthError> {
        let (mut tx, installation) = self.primary.begin(Lane::Write).await?;
        sqlx::query("SET LOCAL lock_timeout = '50ms'")
            .execute(&mut *tx)
            .await
            .map_err(Error::from)?;
        lock_project_work(&mut tx, project).await?;
        let caller = self
            .check_access(&mut tx, access, Audience::Agent, installation.authority_epoch)
            .await?;
        let events =
            carry_generation(&mut tx, caller.issuer_id(), caller.generation(), Some(project))
                .await?;
        if !events.is_empty() {
            mark_semantic(&mut tx).await?;
        }
        finish_transaction(tx, events, false).await?;
        Ok(())
    }
}
