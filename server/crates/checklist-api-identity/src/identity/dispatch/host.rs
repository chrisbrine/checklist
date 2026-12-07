use super::{Route, bearer, mutation, owner_headers, receipt_json, typed};
use axum::http::HeaderMap;
use checklist_domain::identity::MachineHost;
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::identity::IdentityService;
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Association {
    host: MachineHost,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rename {
    name: String,
}

pub(super) async fn update(
    service: &IdentityService,
    route: Route,
    target: Option<&str>,
    headers: &HeaderMap,
    body: Value,
) -> Result<Value, AuthError> {
    let signature = owner_headers(headers)?;
    let signed = mutation(headers, signature.as_ref())?;
    let token = bearer(headers)?;
    let target = target.ok_or(Error::InvalidInput)?;
    let receipt = match route {
        Route::AssociateHost => {
            let request: Association = typed(body)?;
            service
                .associate_host(token, signed, target, request.host)
                .await?
        }
        Route::RenameHost => {
            let request: Rename = typed(body)?;
            let id = Uuid::parse_str(target).map_err(|_| Error::InvalidInput)?;
            service
                .rename_host(token, signed, id, &request.name)
                .await?
        }
        _ => return Err(Error::InvalidInput.into()),
    };
    receipt_json(receipt, None)
}
