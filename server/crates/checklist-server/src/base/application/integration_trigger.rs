//! On-access async integration sync and write-back trigger middleware (`CL-1030`).
use axum::{
    Router,
    extract::Request,
    http::StatusCode,
    middleware::{self, Next},
    response::Response,
};
use checklist_api_integrations::registry::shared_provider_registry;
use checklist_integration_runner::{
    AccessPassRunner, IntegrationRuntime, OnAccessTrigger, RunnerFuture, is_excluded_access_path,
    run_access_pass, runtime_for_store,
};
use checklist_integration_writeback as wb;
use checklist_store_integrations::scope_integration_work_mutations;
use checklist_store_runtime::Store;
use std::sync::Arc;
#[cfg(test)]
mod tests;
const MAX_WRITEBACK_BATCHES_PER_PASS: usize = 5;
const WRITEBACK_BATCH_LIMIT: usize = 5;
pub(in crate::base) type AccessIntegrationTrigger = OnAccessTrigger<ServerIntegrationPass>;
pub(super) fn new_trigger(store: Arc<Store>) -> AccessIntegrationTrigger {
    let identity = store.primary().identity();
    let pass = ServerIntegrationPass::Server {
        store,
        #[cfg(test)]
        fixed: None,
    };
    OnAccessTrigger::new(identity, Arc::new(pass))
}
/// Wrap `router` with the non-blocking post-response on-access integration trigger.
pub(in crate::base) fn layer(router: Router, trigger: AccessIntegrationTrigger) -> Router {
    router.layer(middleware::from_fn(move |request: Request, next: Next| {
        let trigger = trigger.clone();
        async move { handle_access(trigger, request, next).await }
    }))
}
async fn handle_access(
    trigger: AccessIntegrationTrigger,
    request: Request,
    next: Next,
) -> Response {
    if is_excluded_access_path(request.uri().path()) {
        return next.run(request).await;
    }
    let (response, mutated) = scope_integration_work_mutations(next.run(request)).await;
    let status = response.status();
    if mutated && status.is_success() {
        trigger.mark_pending_and_on_access();
    } else if status.is_success() || status == StatusCode::NOT_MODIFIED {
        trigger.on_access();
    }
    response
}
pub(in crate::base) enum ServerIntegrationPass {
    Server {
        store: Arc<Store>,
        #[cfg(test)]
        fixed: Option<Arc<IntegrationRuntime>>,
    },
    #[cfg(test)]
    Custom(Arc<dyn AccessPassRunner>),
}
impl AccessPassRunner for ServerIntegrationPass {
    fn run_pass(&self) -> RunnerFuture<'_, i64> {
        match self {
            #[cfg(test)]
            Self::Server { store, fixed } => run_server_pass(store, fixed.as_ref()),
            #[cfg(not(test))]
            Self::Server { store } => run_server_pass(store, None),
            #[cfg(test)]
            Self::Custom(custom) => custom.run_pass(),
        }
    }
}
fn run_server_pass(
    store: &Store,
    fixed: Option<&Arc<IntegrationRuntime>>,
) -> RunnerFuture<'static, i64> {
    let rt = match fixed {
        Some(rt) => Some(Arc::clone(rt)),
        None => runtime_for_store(
            store.primary(),
            store.integrations().clone(),
            shared_provider_registry(),
        ),
    };
    Box::pin(run_access_pass(rt, drain_writeback))
}
async fn drain_writeback(rt: Arc<IntegrationRuntime>) -> bool {
    let executor = Arc::new(wb::EdgeBridgeExecutor::new(rt.edge_client()));
    let cfg = wb::WritebackWorkerConfig::new("checklist-server");
    let worker = wb::WritebackOutboxWorker::new(rt.store().clone(), rt.registry(), executor, cfg);
    for _ in 0..MAX_WRITEBACK_BATCHES_PER_PASS {
        if let Some(needs_retry) = drain_step(&worker).await {
            return needs_retry;
        }
    }
    false
}
async fn drain_step(worker: &wb::WritebackOutboxWorker<wb::EdgeBridgeExecutor>) -> Option<bool> {
    match worker.drain_once().await {
        Ok(s)
            if s.leased < WRITEBACK_BATCH_LIMIT
                || s.applied + s.skipped + s.failed + s.retried == 0 =>
        {
            Some(false)
        }
        Ok(_) => None,
        Err(err) => {
            tracing::warn!(code = err.code(), "integration write-back drain refused");
            Some(true)
        }
    }
}
