use super::*;
use checklist_domain::authority::{BatchClaimScope, FileScopeLookup, TransferClaimScope};

pub(super) async fn mint(
    service: &IdentityService,
    headers: &HeaderMap,
    body: Value,
) -> Result<Value, AuthError> {
    let token = bearer(headers)?;
    if body.get("file_scope").is_some() {
        return mint_scoped(service, token, typed(body)?).await;
    }
    empty(&body)?;
    let audience = match token.split_once('.').map(|(audience, _)| audience) {
        Some("owner") => Audience::Owner,
        Some("agent") => Audience::Agent,
        Some("machine") => Audience::Machine,
        _ => return Err(AuthError::Unauthenticated),
    };
    let admission = service.mint(token, audience).await?;
    Ok(json!({"command_id":admission.command_id.as_uuid(),"command_admission":admission.proof()}))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScopeAdmission {
    file_scope: bool,
    batch_claim: Option<BatchClaimScope>,
    transfer_accept: Option<TransferClaimScope>,
}

async fn mint_scoped(
    service: &IdentityService,
    token: &str,
    scope: ScopeAdmission,
) -> Result<Value, AuthError> {
    if !scope.file_scope {
        return Err(Error::InvalidInput.into());
    }
    let lookup = match (scope.batch_claim, scope.transfer_accept) {
        (Some(batch), None) => Some(FileScopeLookup::Batch(batch)),
        (None, Some(transfer)) => Some(FileScopeLookup::Transfer(transfer)),
        (None, None) => None,
        (Some(_), Some(_)) => return Err(Error::InvalidInput.into()),
    };
    let (admission, binding, files) = service.mint_for_file_scopes(token, lookup.as_ref()).await?;
    Ok(
        json!({"command_id":admission.command_id.as_uuid(), "command_admission":admission.proof(),
        "file_scope_binding":binding,"frozen_file_scopes":files}),
    )
}
