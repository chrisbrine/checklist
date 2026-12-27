//! Setup routes, credential staging, MCP tools, scope suggestions, browser projection, and CLI stdin (`CL-751`).

pub mod app_flow;
pub mod auth;
pub mod browser;
mod browser_types;
pub mod catalog;
pub mod cli_stdin;
pub mod commands;
pub mod error;
pub mod http;
pub mod queries;
mod queries_preview;
mod queries_scopes;
pub mod registry;
pub mod sanitize;
pub mod staging;
pub mod suggestions;
pub mod types;

use std::sync::Arc;

use axum::Router;
use checklist_api_base::ProjectResponse;
use checklist_integration_core::IntegrationProviderRegistry;
use checklist_integration_edge::IntegrationEdgeClient;
use checklist_store_runtime::{Store, identity::IdentityService};
use serde_json::{Map, Value};

use crate::error::{ApiError, bad};

#[derive(Clone)]
pub struct IntegrationApiService {
    pub store: Arc<Store>,
    pub identity: Arc<IdentityService>,
    pub edge: Arc<IntegrationEdgeClient>,
    pub registry: Arc<IntegrationProviderRegistry>,
    pub(crate) on_check_started: Option<Arc<dyn Fn(String) + Send + Sync>>,
    pub(crate) respond: Option<ProjectResponse>,
}

impl IntegrationApiService {
    pub fn new(
        store: Arc<Store>,
        identity: Arc<IdentityService>,
        edge: Arc<IntegrationEdgeClient>,
        registry: Arc<IntegrationProviderRegistry>,
    ) -> Self {
        Self {
            store,
            identity,
            edge,
            registry,
            on_check_started: None,
            respond: None,
        }
    }

    pub fn with_on_check_started(mut self, hook: Arc<dyn Fn(String) + Send + Sync>) -> Self {
        self.on_check_started = Some(hook);
        self
    }

    pub fn with_respond(mut self, respond: ProjectResponse) -> Self {
        self.respond = Some(respond);
        self
    }

    pub fn router(&self) -> Router {
        http::router(self.clone())
    }
}

pub(crate) fn take_opt_str(
    map: &mut Map<String, Value>,
    k: &str,
) -> Result<Option<String>, ApiError> {
    match map.remove(k) {
        Some(Value::String(s)) => Ok(Some(s)),
        Some(Value::Null) | None => Ok(None),
        Some(_) => Err(bad(k, "must be string")),
    }
}
