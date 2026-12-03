use super::*;

impl ReadContext<'_> {
    pub async fn raw_bound_message(
        &self,
        access: &str,
        project: Option<&str>,
        receipt: &checklist_store_admission::Receipt,
    ) -> Result<Option<Box<serde_json::value::RawValue>>, AuthError> {
        use checklist_store_admission::{ReceiptBody, ReceiptOutcome, Terminal};
        let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Payload(payload))) =
            &receipt.outcome
        else {
            return Ok(None);
        };
        let project = project
            .ok_or_else(|| Error::receipt_unavailable(&receipt.command_id, Error::InvalidInput))?;
        self.read_bound_message(access, project, &receipt.command_id, *payload)
            .await
            .map(Some)
            .map_err(|error| match error {
                AuthError::Store(Error::ResultExpired) => error,
                error => Error::receipt_unavailable(&receipt.command_id, error.into()).into(),
            })
    }

    async fn read_bound_message(
        &self,
        access: &str,
        project: &str,
        command_id: &str,
        payload: Uuid,
    ) -> Result<Box<serde_json::value::RawValue>, AuthError> {
        let audience = audience(access)?;
        let (mut tx, subject) = self.scoped_snapshot(access, audience).await?;
        lock_receipt_removal(&mut tx, Some(project)).await?;
        checklist_store_media_decisions::check_deletion_projection(
            &mut tx,
            &subject.principal,
            command_id,
        )
        .await?;
        grants(
            &mut tx,
            &subject,
            Some(project),
            Some(AgentAction {
                method: "message_send",
                capability: "message_send",
                role: "worker",
                permission: Permission::Write,
            }),
        )
        .await?;
        if audience == Audience::Owner {
            self.credentials
                .check_original_device(&mut tx, &subject, command_id.parse()?)
                .await?;
        }
        let valid: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM checklist.commands WHERE principal=$1 AND command_id=$2
               AND project_id=$3 AND method='message_send' AND state='succeeded' AND payload_id=$4
               AND (protected_refcount>0 OR replay_until>clock_timestamp()))",
        )
        .bind(&subject.principal)
        .bind(command_id)
        .bind(project)
        .bind(payload)
        .fetch_one(&mut *tx)
        .await?;
        if !valid {
            return Err(Error::ResultExpired.into());
        }
        let body = checklist_store_admission::read_raw_receipt_payload(&mut tx, payload).await?;
        tx.commit().await?;
        Ok(body)
    }
}
