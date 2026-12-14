use super::{
    IdentityService, Route, Routes, bearer, data, grants, mutation, owner_headers, receipt_json,
    typed,
};
use axum::http::HeaderMap;
use checklist_store_core::{AuthError, Error};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

pub(super) async fn dispatch(
    state: &Routes,
    route: Route,
    issuer: Option<&str>,
    headers: &HeaderMap,
    body: Value,
) -> Result<Value, AuthError> {
    match route {
        Route::ContainerWorkspace => select(&state.service, headers, body).await,
        Route::RevokeContainerWorkspace => revoke(&state.service, issuer, headers, body).await,
        Route::ContainerRouteConflict => data(
            (state.service)
                .record_route_conflict(bearer(headers)?, typed(body)?)
                .await?,
        ),
        Route::ReplaceMachineGrants => grants::replace(state, issuer, headers, body).await,
        _ => Err(Error::InvalidInput.into()),
    }
}

async fn select(
    service: &IdentityService,
    headers: &HeaderMap,
    body: Value,
) -> Result<Value, AuthError> {
    data(
        service
            .container_workspace(bearer(headers)?, typed(body)?)
            .await?,
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Project {
    project_id: Uuid,
}

async fn revoke(
    service: &IdentityService,
    root: Option<&str>,
    headers: &HeaderMap,
    body: Value,
) -> Result<Value, AuthError> {
    let root = root.ok_or(Error::InvalidInput)?;
    let target: Project = typed(body)?;
    let proof = owner_headers(headers)?;
    let signed = mutation(headers, proof.as_ref())?;
    let receipt = service
        .revoke_container_workspace(
            bearer(headers)?,
            signed,
            &target.project_id.to_string(),
            root,
        )
        .await?;
    receipt_json(receipt, None)
}
