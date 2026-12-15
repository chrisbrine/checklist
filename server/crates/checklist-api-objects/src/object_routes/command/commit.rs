use super::{Caller, Failure, Intent, Issuer, ObjectCommands};
use axum::http::{Extensions, StatusCode};
use checklist_object_operations::uploads::{CommitOperation, lock_commit_scope};
use checklist_store_admission::{OperationState, Receipt, ReceiptOutcome};
use checklist_store_core::Error;
use checklist_store_runtime::identity::AgentAction;

pub(super) type DecodeBudget<'a> = (checklist_api_base::ReserveOutput, &'a Extensions);

pub(super) fn preserve_unknown_command(failure: Failure, command_id: &str) -> Failure {
    if failure.command.is_some() {
        failure
    } else {
        failure.with_command(command_id.to_owned(), "unknown")
    }
}

pub(super) fn preserve_ambiguous_write(
    failure: Failure,
    intent: &Intent,
    command_id: &str,
) -> Failure {
    if failure.command.is_some() {
        return failure;
    }
    let ambiguous = failure.code == "COMMAND_ADMISSION_REQUIRED"
        || (failure.code == "OBJECT_TRANSFER_IN_FLIGHT" && matches!(intent, Intent::Add(..)))
        || failure.status == StatusCode::SERVICE_UNAVAILABLE
        || failure.code == "STORE_UNAVAILABLE";
    if ambiguous {
        failure.with_command(command_id.to_owned(), "unknown")
    } else {
        failure
    }
}

pub(super) async fn settle_commit(
    commands: &ObjectCommands,
    caller: &Caller<'_>,
    issuer: &Issuer<'_>,
    (intent, project): (&Intent, &str),
    (proof_digest, agent_action, budget): (Option<String>, AgentAction, Option<DecodeBudget<'_>>),
    receipt: Receipt,
) -> Result<Receipt, Failure> {
    let ReceiptOutcome::Operation(operation) = &receipt.outcome else {
        return Ok(receipt);
    };
    let (upload, command) = match intent {
        Intent::Commit(upload, command, _) => (*upload, *command),
        Intent::Add(command, input) => (input.staged_upload, *command),
        _ => return Ok(receipt),
    };
    if !matches!(
        operation.state,
        OperationState::Queued | OperationState::Running
    ) {
        return Ok(receipt);
    }
    drive_upload_commit(
        commands,
        caller,
        issuer,
        project,
        CommitOperation {
            id: operation.id,
            command,
            upload,
        },
        (proof_digest.as_deref().unwrap_or_default(), budget),
    )
    .await
    .map_err(|failure| preserve_unknown_command(failure, &receipt.command_id))?;
    let updated = if issuer.owner {
        commands
            .identity
            .owner_receipt(caller.access, Some(project), &receipt.command_id)
            .await
    } else {
        commands
            .identity
            .agent_receipt(caller.access, project, agent_action, &receipt.command_id)
            .await
    }
    .map_err(|error| preserve_unknown_command(Failure::from(error), &receipt.command_id))?;
    Ok(updated)
}

async fn drive_upload_commit(
    routes: &ObjectCommands,
    caller: &Caller<'_>,
    issuer: &Issuer<'_>,
    project: &str,
    operation: CommitOperation,
    (proof_digest, budget): (&str, Option<DecodeBudget<'_>>),
) -> Result<(), Failure> {
    let begin = async || {
        let mut db = routes.transaction().await?;
        lock_commit_scope(&mut db, project).await?;
        routes.authorize(&mut db, caller, issuer, project).await?;
        Ok::<_, Failure>(db)
    };
    let mut db = begin().await?;
    let plan = routes
        .objects
        .start_commit_operation(&mut db, project, issuer, operation, proof_digest)
        .await?;
    checklist_store_admission::commit_upload_drive(db, operation.id).await?;
    if let Some(plan) = plan {
        let result = routes
            .objects
            .copy_with_reservation(&plan, |bytes| {
                budget.and_then(|(reserve, ext)| reserve(ext, bytes))
            })
            .await?;
        let mut db = begin().await?;
        routes
            .objects
            .finish_commit_operation(&mut db, project, issuer, operation, result)
            .await?;
        db.commit().await.map_err(Error::from)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::object_routes::AttachmentCommand;
    use checklist_store_core::AuthError;
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn ambiguous_store_unavailable_preserves_command_id_and_unknown_outcome() {
        let cmd_id = Uuid::new_v4();
        let id = cmd_id.to_string();
        let add = AttachmentCommand::add(
            json!({
                "task_id": "t1",
                "staged_upload": Uuid::new_v4(),
                "name": "report.txt",
                "expected_sha256": checklist_domain::identity::Digest::hash(b"fixture")
            }),
            cmd_id,
        )
        .unwrap();
        let store_err = Failure::from(AuthError::Store(Error::Database(None)));
        assert_eq!(store_err.code, "STORE_UNAVAILABLE");
        assert_eq!(store_err.status, StatusCode::SERVICE_UNAVAILABLE);
        assert!(store_err.command.is_none());

        let preserved = preserve_ambiguous_write(store_err, &add.intent, &id);
        assert_eq!(preserved.code, "STORE_UNAVAILABLE");
        assert_eq!(preserved.command, Some((id.clone(), "unknown")));

        let post_commit = preserve_unknown_command(Failure::from(Error::Database(None)), &id);
        assert_eq!(post_commit.code, "STORE_UNAVAILABLE");
        assert_eq!(post_commit.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(post_commit.command, Some((id.clone(), "unknown")));

        let already_tagged = Failure::from(Error::receipt_unavailable(&id, Error::Database(None)));
        let kept = preserve_unknown_command(already_tagged, "other-id");
        assert_eq!(kept.code, "RECEIPT_UNAVAILABLE");
        assert_eq!(kept.command, Some((id.clone(), "unknown")));

        let definite = preserve_ambiguous_write(Failure::from(Error::NotFound), &add.intent, &id);
        assert_eq!(definite.code, "NOT_FOUND");
        assert!(definite.command.is_none());
    }
}
