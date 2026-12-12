use super::{Routes, bearer, mutation, owner_headers, receipt_json, typed, validate_grant};
use axum::http::HeaderMap;
use checklist_store_core::{AuthError, Error};
use serde::Deserialize;
use serde_json::Value;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replacement {
    capabilities: Vec<String>,
    all_projects: Option<bool>,
}

pub(super) async fn replace(
    state: &Routes,
    issuer: Option<&str>,
    headers: &HeaderMap,
    body: Value,
) -> Result<Value, AuthError> {
    let signature = owner_headers(headers)?;
    let signed = mutation(headers, signature.as_ref())?;
    let request: Replacement = typed(body)?;
    let count = request.capabilities.len();
    let capabilities: BTreeSet<_> = request.capabilities.into_iter().collect();
    if capabilities.len() != count {
        return Err(Error::InvalidInput.into());
    }
    validate_grant(state.known_capability, &capabilities)?;
    let receipt = state
        .service
        .replace_machine_grants(
            bearer(headers)?,
            signed,
            issuer.ok_or(Error::InvalidInput)?,
            capabilities,
            request.all_projects,
        )
        .await?;
    receipt_json(receipt, None)
}
