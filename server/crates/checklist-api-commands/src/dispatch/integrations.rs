//! Dispatch for `INTEGRATION_COMMAND_NAMES` -> `checklist_api_integrations::commands`.

use super::Command;
use crate::Commands;
use checklist_api_integrations::commands::{
    CheckStartOutcome, CommandInput, INTEGRATION_COMMAND_NAMES, dispatch_command,
    start_check_with_observer,
};
use checklist_api_integrations::error::ApiError;
use checklist_api_integrations::registry::service_from_runtime;
use checklist_integration_runner::server_hook::spawn_check_run_for_store;
use checklist_store_admission::{Operation, OperationState, Receipt, ReceiptBody, ReceiptOutcome};
use checklist_store_projects::ReadError;
use futures_util::future::BoxFuture;
use serde_json::json;

impl Commands {
    pub(super) fn dispatch_integrations<'a>(
        &'a self,
        command: Command<'a>,
    ) -> BoxFuture<'a, Result<Option<Receipt>, ReadError>> {
        Box::pin(self.run_dispatch_integrations(command))
    }

    async fn run_dispatch_integrations(
        &self,
        command: Command<'_>,
    ) -> Result<Option<Receipt>, ReadError> {
        if !INTEGRATION_COMMAND_NAMES.contains(&command.method) {
            return Ok(None);
        }
        let cfg = self.0.config();
        let svc = service_from_runtime(cfg.store.clone(), cfg.identity.clone());
        let input = CommandInput {
            access: command.access,
            method: command.method,
            project_id: command.input.project.as_deref(),
            args: &command.input.args,
            mutation: command.mutation(),
        };
        if command.method == "integration_check_start" {
            let outcome = start_check_with_observer(&svc, input)
                .await
                .map_err(ApiError::into_read_error)?;
            if let Some(run_id) = outcome.run_id.clone() {
                spawn_check_run_for_store(
                    cfg.store.primary(),
                    cfg.store.integrations().clone(),
                    svc.registry.clone(),
                    run_id,
                );
            }
            return Ok(Some(project_check_start_receipt(outcome)));
        }
        dispatch_command(&svc, input)
            .await
            .map(Some)
            .map_err(ApiError::into_read_error)
    }
}

fn project_check_start_receipt(outcome: CheckStartOutcome) -> Receipt {
    let Receipt {
        command_id,
        outcome: rec_outcome,
    } = outcome.receipt;
    let projected = match rec_outcome {
        ReceiptOutcome::Operation(Operation {
            id,
            revision,
            state: state @ (OperationState::Queued | OperationState::Running),
            outcome_unknown,
            recoverable,
        }) => {
            let state_str = if state == OperationState::Queued {
                "queued"
            } else {
                "running"
            };
            let data = json!({
                "id": id,
                "operation_id": id,
                "run_id": outcome.run_id,
                "joined": outcome.joined.unwrap_or(false),
                "scope": outcome.scope,
                "project_id": outcome.project_id,
                "state": state_str,
                "revision": revision,
            });
            ReceiptOutcome::Operation(Operation {
                id,
                revision,
                state: OperationState::Succeeded(ReceiptBody::Inline(data)),
                outcome_unknown,
                recoverable,
            })
        }
        other => other,
    };
    Receipt {
        command_id,
        outcome: projected,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use checklist_api_integrations::commands::CheckRunScopeKind;
    use checklist_api_registry_core::wire_receipt;
    use uuid::Uuid;

    #[test]
    fn mcp_check_start_wire_receipt_preserves_operation_id_run_id_and_joined() {
        for joined in [false, true] {
            let op_id = Uuid::new_v4();
            let cmd_id = Uuid::new_v4().to_string();
            let outcome = CheckStartOutcome {
                command_id: cmd_id.clone(),
                receipt: Receipt {
                    command_id: cmd_id.clone(),
                    outcome: ReceiptOutcome::Operation(Operation {
                        id: op_id,
                        revision: 1,
                        state: OperationState::Queued,
                        outcome_unknown: false,
                        recoverable: false,
                    }),
                },
                run_id: Some("run-mcp-42".into()),
                joined: Some(joined),
                scope: CheckRunScopeKind::Project,
                project_id: Some("proj-a".into()),
            };
            let (status, wire) =
                wire_receipt(project_check_start_receipt(outcome), true, None, None);
            assert!(status.is_success());
            assert_eq!(wire["command_id"], cmd_id);
            assert_eq!(wire["operation_id"], op_id.to_string());
            assert_eq!(wire["data"]["operation_id"], op_id.to_string());
            assert_eq!(wire["data"]["run_id"], "run-mcp-42");
            assert_eq!(wire["data"]["joined"], joined);
            assert_eq!(wire["data"]["scope"], "project");
            assert_eq!(wire["data"]["project_id"], "proj-a");
            assert_eq!(wire["data"]["state"], "queued");
            assert_eq!(wire["data"]["revision"], 1);
        }
    }
}
