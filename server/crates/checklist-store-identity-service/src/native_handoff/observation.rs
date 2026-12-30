use super::Observation;
use crate::desktop_observations::{Target, desktop_context};
use checklist_store_core::AuthError;
use checklist_store_identity_access::IdentityService;
use checklist_store_native_service::native_handoff as service;
use serde_json::Value;

pub async fn native_handoff_observe(
    identity: &IdentityService,
    access: &str,
    target: &Target,
    observation: Observation,
) -> Result<Value, AuthError> {
    service::validate_observation(target, &observation)?;
    let (context, policy) = desktop_context(identity, access, target, false).await?;
    service::native_handoff_observe(context, target, observation, &policy).await
}
