//! Production composition for the HTTP and MCP application surfaces.

mod assembly;
mod browser_routes;
mod gitea_webhook;
mod host;
mod objects;
mod route_index;
mod routes;
#[cfg(test)]
mod tests;

pub use browser_routes::BrowserRoute;
pub use checklist_api_catalog::catalog_capabilities;
pub use checklist_api_registry_core::{
    ActiveReceiptWait, BOUNDED_RAW_BYTES, Config, ObjectServices, ReceiptWaitDeadline,
    ReceiptWaitState, Routers,
};
#[cfg(feature = "difftest-fixture")]
pub use routes::{Access, Route, deployment_routes};

use axum::Router;
use checklist_api::{activity::Events, base::ReserveOutput};
use checklist_api_base::ProjectResponse;
use checklist_api_mcp::McpService;
use checklist_api_registry_core::{
    AwaitedReceipt, Input, ProjectRaw, RegistryCore, RegistryDispatch,
};
use checklist_store_admission::Receipt;
use checklist_store_core::AuthError;
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{Mutation, ReceiptLocator};
use futures_util::future::BoxFuture;
use serde_json::Value;
use std::{sync::Arc, time::Duration};
use tokio::sync::watch;

#[derive(Clone)]
pub struct Registry {
    pub(super) core: RegistryCore,
    pub(super) dispatch: Arc<dyn RegistryDispatch>,
    pub(super) mcp: McpService,
    pub(super) object_retention: Option<Arc<checklist_api_objects::object_retention::Routes>>,
}

struct CoreDispatch(RegistryCore);

impl RegistryDispatch for CoreDispatch {
    fn dispatch_command<'a>(
        &'a self,
        access: &'a str,
        method: &'a str,
        input: &'a Input,
        mutation: Mutation<'a>,
    ) -> BoxFuture<'a, Result<Receipt, ReadError>> {
        Box::pin(run_dispatch_command(
            &self.0, access, method, input, mutation,
        ))
    }

    fn message_wire<'a>(
        &'a self,
        access: &'a str,
        project: Option<&'a str>,
        receipt: &'a Receipt,
    ) -> BoxFuture<'a, Result<Option<String>, AuthError>> {
        checklist_api_commands::message_wire(&self.0, access, project, receipt)
    }

    fn await_addressed<'a>(
        &'a self,
        access: &'a str,
        locator: ReceiptLocator,
        project: Option<&'a str>,
        wait: Option<Duration>,
        transport: Option<&'a ReceiptWaitDeadline>,
    ) -> BoxFuture<'a, AwaitedReceipt> {
        checklist_api_commands::await_addressed(&self.0, access, locator, project, wait, transport)
    }

    fn read_named<'a>(
        &'a self,
        access: &'a str,
        method: &'a str,
        args: &'a Value,
    ) -> BoxFuture<'a, Result<Value, ReadError>> {
        Box::pin(run_read_named(&self.0, access, method, args))
    }
}

async fn run_dispatch_command(
    core: &RegistryCore,
    access: &str,
    method: &str,
    input: &Input,
    mutation: Mutation<'_>,
) -> Result<Receipt, ReadError> {
    if let Some(receipt) =
        checklist_api_commands_work::dispatch_work(core, access, method, input, mutation).await?
    {
        return Ok(receipt);
    }
    checklist_api_commands::dispatch_command(core, access, method, input, mutation).await
}

async fn run_read_named(
    core: &RegistryCore,
    access: &str,
    method: &str,
    args: &Value,
) -> Result<Value, ReadError> {
    checklist_api_registry_core::validation::validate(method, args)?;
    if let Some(value) =
        checklist_api_reads_workflow::read_named(core, access, method, args).await?
    {
        return Ok(value);
    }
    checklist_api_reads::read_named(core, access, method, args).await
}

impl Registry {
    pub fn new(
        config: Config,
        wakes: watch::Receiver<()>,
        respond: ProjectResponse,
        respond_raw: ProjectRaw,
        reserve: ReserveOutput,
    ) -> Self {
        let object_retention = config.objects.as_ref().map(|services| {
            Arc::new(checklist_api_objects::object_retention::Routes::new(
                config.identity.clone(),
                config.pool.clone(),
                config.store.identity().incarnation,
                &config.cursor_key,
                services.objects.clone(),
            ))
        });
        let core = RegistryCore::new(config, wakes, respond, respond_raw, reserve);
        let dispatch: Arc<dyn RegistryDispatch> = Arc::new(CoreDispatch(core.clone()));
        let mcp = McpService::new(core.clone(), dispatch.clone());
        Self {
            core,
            dispatch,
            mcp,
            object_retention,
        }
    }

    pub fn protect_mcp(&self, router: Router) -> Router {
        checklist_api_mcp::protect(self.mcp.clone(), router)
    }

    pub fn set_shutdown(&self, shutdown: watch::Receiver<bool>) {
        self.core.events().set_shutdown(shutdown);
    }
}
