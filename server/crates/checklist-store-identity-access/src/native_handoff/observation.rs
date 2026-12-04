use super::Observation;
use crate::{AuthError, IdentityService, desktop_observations::Target};
use checklist_store_native_service::native_handoff as service;
use serde_json::Value;
impl IdentityService {
    pub async fn native_handoff_observe(
        &self,
        access: &str,
        target: &Target,
        observation: Observation,
    ) -> Result<Value, AuthError> {
        service::validate_observation(target, &observation)?;
        let context = self.desktop_context(access, target, false).await?;
        Ok(service::native_handoff_observe(context, target, observation).await?)
    }
}
