use super::{Interruption, Operation, OperationRow, OperationState, resolve};
use crate::AdmissionStore;
use crate::base::{Error, Lane};
use crate::commands::{CommandRow, command_row, lock_removal, project_receipt};
use crate::{
    Access, Authorize, Caller, ReceiptBody, ReceiptOutcome, RemovalScope, Scope, Terminal,
    check_caller,
};
use sqlx::PgConnection;
use uuid::Uuid;

pub(crate) async fn project(
    db: &mut PgConnection,
    row: OperationRow,
    canonical: &CommandRow,
) -> Result<Operation, Error> {
    let state = match row.state.as_str() {
        "queued" if !canonical.expired => OperationState::Queued,
        "running" if !canonical.expired => OperationState::Running,
        "succeeded" => match canonical.projection()? {
            Terminal::Success(body) => OperationState::Succeeded(body),
            Terminal::Failure { .. } => return Err(Error::Conflict),
        },
        "failed" if row.interruption_code.is_some() => {
            if row.interruption_expired {
                return Err(Error::ResultExpired);
            }
            let code = match row.interruption_code.as_deref() {
                Some("OPERATION_INTERRUPTED") => Interruption::Interrupted,
                Some("OPERATION_RESTORED") => Interruption::Restored,
                _ => return Err(Error::Conflict),
            };
            OperationState::Interrupted(code)
        }
        "failed" => {
            let id = row.error_command_id.as_deref().ok_or(Error::Conflict)?;
            OperationState::Failed(private_error(db, &canonical.principal, id).await?)
        }
        _ if canonical.expired => return Err(Error::ResultExpired),
        _ => return Err(Error::Conflict),
    };
    Ok(Operation {
        id: row.id,
        revision: row.revision,
        state,
        outcome_unknown: row.outcome_unknown,
        recoverable: row.recoverable,
    })
}

async fn private_error(
    db: &mut PgConnection,
    principal: &str,
    id: &str,
) -> Result<Terminal, Error> {
    let row = sqlx::query!(
        r#"SELECT outcome_code, result::jsonb AS "result?", payload_id,
                  (state = 'expired' OR COALESCE(replay_until <= clock_timestamp()
                      AND protected_refcount = 0, false)) AS "expired!"
           FROM checklist.commands
           WHERE principal = $1 AND command_id = $2 AND receipt_kind = 'operation_error'
           FOR UPDATE"#,
        principal,
        id
    )
    .fetch_optional(db)
    .await?
    .ok_or(Error::Conflict)?;
    if row.expired {
        return Err(Error::ResultExpired);
    }
    Ok(Terminal::Failure {
        code: row.outcome_code.ok_or(Error::Conflict)?,
        body: match (row.result, row.payload_id) {
            (Some(value), None) => Some(ReceiptBody::Inline(value)),
            (None, Some(id)) => Some(ReceiptBody::Payload(id)),
            (None, None) => None,
            _ => return Err(Error::Conflict),
        },
    })
}

impl AdmissionStore {
    /// Observe an operation. This path never readmits it.
    pub async fn operation_get(
        &self,
        caller: Caller<'_>,
        scope: Scope<'_>,
        id: Uuid,
        policy: &impl Authorize,
    ) -> Result<Operation, Error> {
        let (mut tx, installation) = self.begin(Lane::Read).await?;
        lock_removal(&mut tx, RemovalScope::Store, None, false).await?;
        if scope.project().is_some() {
            lock_removal(&mut tx, RemovalScope::Project, scope.project(), false).await?;
        }
        check_caller(&mut tx, installation.authority_epoch, caller, scope).await?;
        let address = resolve(&mut tx, id, scope.project()).await?;
        if address.principal != caller.principal() {
            return Err(Error::NotFound);
        }
        policy
            .authorize(
                &mut tx,
                caller,
                scope,
                Access::Receipt {
                    method: &address.method,
                },
            )
            .await?;
        let canonical = command_row(&mut tx, &address.principal, &address.command_id)
            .await?
            .ok_or(Error::NotFound)?;
        let receipt = project_receipt(&mut tx, canonical).await?;
        tx.commit().await?;
        match receipt.outcome {
            ReceiptOutcome::Operation(operation) => Ok(operation),
            _ => Err(Error::Conflict),
        }
    }
}
