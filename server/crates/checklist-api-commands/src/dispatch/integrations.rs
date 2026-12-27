//! Dispatch for `INTEGRATION_COMMAND_NAMES` -> `checklist_api_integrations::commands`.

use super::Command;
use crate::Commands;
use checklist_api_integrations::IntegrationApiService;
use checklist_api_integrations::commands::{
    CommandInput, INTEGRATION_COMMAND_NAMES, dispatch_command, start_check_with_observer,
};
use checklist_api_integrations::error::ApiError;
use checklist_api_integrations::registry::service_from_runtime;
use checklist_integration_runner::server_hook::spawn_check_run_for_store;
use checklist_store_admission::Receipt;
use checklist_store_projects::ReadError;
use futures_util::future::BoxFuture;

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
            return self.dispatch_check_start(&svc, input).await.map(Some);
        }
        dispatch_command(&svc, input)
            .await
            .map(Some)
            .map_err(ApiError::into_read_error)
    }

    async fn dispatch_check_start(
        &self,
        svc: &IntegrationApiService,
        input: CommandInput<'_>,
    ) -> Result<Receipt, ReadError> {
        let outcome = start_check_with_observer(svc, input)
            .await
            .map_err(ApiError::into_read_error)?;
        let store = self.0.config().store.clone();
        if let Some(run_id) = outcome.run_id {
            spawn_check_run_for_store(
                store.primary(),
                store.integrations().clone(),
                svc.registry.clone(),
                run_id,
            );
        }
        Ok(outcome.receipt)
    }
}

#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use checklist_api_registry_core::wire_receipt;
    use checklist_store_admission::{Operation, OperationState, Receipt, ReceiptOutcome};
    use serde_json::json;
    use uuid::Uuid;

    #[test]
    fn queued_and_running_check_start_receipts_stay_accepted() {
        let op = Uuid::new_v4();
        let cmd = Uuid::new_v4().to_string();
        for (state, expected_state) in [
            (OperationState::Queued, "queued"),
            (OperationState::Running, "running"),
        ] {
            let r = Receipt {
                command_id: cmd.clone(),
                outcome: ReceiptOutcome::Operation(Operation {
                    id: op,
                    revision: 2,
                    state,
                    outcome_unknown: false,
                    recoverable: false,
                }),
            };
            let (status, wire) = wire_receipt(r, true, None, None);
            assert_eq!(status, StatusCode::ACCEPTED);
            assert_eq!(
                wire,
                json!({
                    "command_id": cmd,
                    "command_outcome": "accepted",
                    "operation_id": op,
                    "data": { "id": op, "state": expected_state, "revision": 2 },
                })
            );
        }
    }
}
