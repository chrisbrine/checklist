//! Dispatch for `INTEGRATION_COMMAND_NAMES` -> `checklist_api_integrations::commands`.

use super::Command;
use crate::Commands;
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
            let outcome = start_check_with_observer(&svc, input)
                .await
                .map_err(ApiError::into_read_error)?;
            if let Some(run_id) = outcome.run_id {
                spawn_check_run_for_store(
                    cfg.store.primary(),
                    cfg.store.integrations().clone(),
                    svc.registry.clone(),
                    run_id,
                );
            }
            return Ok(Some(outcome.receipt));
        }
        dispatch_command(&svc, input)
            .await
            .map(Some)
            .map_err(ApiError::into_read_error)
    }
}
