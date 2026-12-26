//! Integration read query dispatch (`INTEGRATION_QUERY_NAMES` + `external_item_get`).

use std::sync::Arc;

use checklist_api_integrations::auth::authorized_read_projects;
use checklist_api_integrations::error::ApiError;
use checklist_api_integrations::queries::{INTEGRATION_QUERY_NAMES, dispatch_query};
use checklist_api_integrations::registry::{
    edge_client_from_env, service_from_runtime, shared_provider_registry,
};
use checklist_api_integrations::sanitize::reject_raw_credentials_in_json;
use checklist_api_registry_core::RegistryCore;
use checklist_integration_intake::{
    EdgeClientFetcher, ExternalItemGetRequest, IntakeError, IntegrationIntakeService,
    MemoryAttachmentStager,
};
use checklist_store_core::Error;
use checklist_store_integrations::IntegrationStoreError;
use checklist_store_projects::ReadError;
use serde_json::{Value, json};

pub(crate) async fn read_integrations(
    core: &RegistryCore,
    access: &str,
    method: &str,
    args: &Value,
) -> Result<Option<Value>, ReadError> {
    if INTEGRATION_QUERY_NAMES.contains(&method) {
        let cfg = core.config();
        let svc = service_from_runtime(cfg.store.clone(), cfg.identity.clone());
        return dispatch_query(&svc, access, method, args)
            .await
            .map(Some)
            .map_err(ApiError::into_read_error);
    }
    if method == "external_item_get" {
        return read_external_item(core, access, args).await.map(Some);
    }
    Ok(None)
}

async fn read_external_item(
    core: &RegistryCore,
    access: &str,
    args: &Value,
) -> Result<Value, ReadError> {
    reject_raw_credentials_in_json(args).map_err(ApiError::into_read_error)?;
    let req: ExternalItemGetRequest =
        serde_json::from_value(args.clone()).map_err(|_| Error::InvalidInput)?;
    let cfg = core.config();
    let _ = authorized_read_projects(
        &cfg.identity,
        access,
        Some(&req.project_id),
        "external_item_get",
    )
    .await
    .map_err(ApiError::into_read_error)?;
    let intake = IntegrationIntakeService::new(
        cfg.store.primary(),
        shared_provider_registry(),
        Arc::new(EdgeClientFetcher::new(edge_client_from_env())),
        Arc::new(MemoryAttachmentStager::new()),
    );
    let result = intake
        .external_item_get_with_snapshot(&req, None)
        .await
        .map_err(map_intake_error)?;
    serde_json::to_value(result).map_err(|_| Error::Conflict.into())
}

fn map_intake_error(err: IntakeError) -> ReadError {
    if let Some(code) = err.refusal_code() {
        return ReadError::Rule(code.as_str(), json!({ "detail": err.to_string() }));
    }
    match err {
        IntakeError::InvalidInput(msg) => {
            ReadError::Rule("INVALID_INPUT", json!({ "detail": msg }))
        }
        IntakeError::Store(IntegrationStoreError::NotFound) => Error::NotFound.into(),
        IntakeError::Store(IntegrationStoreError::InvalidInput(msg)) => {
            ReadError::Rule("INVALID_INPUT", json!({ "detail": msg }))
        }
        IntakeError::Store(IntegrationStoreError::RevisionConflict { current_revision }) => {
            ReadError::Rule(
                "REVISION_CONFLICT",
                json!({ "current_revision": current_revision }),
            )
        }
        IntakeError::Store(IntegrationStoreError::Store(e)) | IntakeError::Database(e) => e.into(),
        IntakeError::Edge {
            reason_code,
            message,
            ..
        } => {
            let mut d = json!({ "detail": message });
            if let Some(r) = reason_code {
                d["reason_code"] = json!(r.as_str());
            }
            ReadError::Rule("INTEGRATION_PROVIDER_UNAVAILABLE", d)
        }
        _ => ReadError::Rule("CONFLICT", json!({ "detail": err.to_string() })),
    }
}
