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
        role_grants(
            &mut tx,
            &subject,
            Some(project),
            AgentAction {
                method: "message_send",
                capability: "message_send",
                role: "worker",
                permission: Permission::Write,
            },
            &["worker", "reviewer"],
        )
        .await?;
        if audience == Audience::Owner {
            self.credentials
                .check_original_device(&mut tx, &subject, command_id.parse()?)
                .await?;
        }
        let body = checklist_store_admission::read_live_message_payload(
            &mut tx,
            &subject.principal,
            project,
            command_id,
            payload,
        )
        .await?;
        tx.commit().await?;
        Ok(body)
    }
}

pub(super) async fn role_grants(
    db: &mut PgConnection,
    subject: &CredentialIdentity,
    project: Option<&str>,
    action: AgentAction,
    roles: &[&'static str],
) -> Result<Vec<(String, i64)>, Error> {
    if subject.audience == Audience::Owner {
        return grants(db, subject, project, Some(action)).await;
    }
    let mut permitted = Vec::new();
    for &role in roles {
        match grants(db, subject, project, Some(AgentAction { role, ..action })).await {
            Ok(projects) => permitted.extend(projects),
            Err(Error::Unauthorized) => (),
            Err(error) => return Err(error),
        }
    }
    permitted.sort_unstable();
    permitted.dedup();
    if project.is_some() && permitted.is_empty() {
        return Err(Error::Unauthorized);
    }
    Ok(permitted)
}
