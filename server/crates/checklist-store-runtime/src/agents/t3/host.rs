use super::{HostObservation, LeaseRequest, T3};
use crate::identity::AuthError;
use checklist_domain::identity::Audience;
use checklist_store_agent_service::agents::t3 as service;
use serde_json::Value;
impl T3 {
    pub async fn lease(&self, access: &str, input: LeaseRequest) -> Result<Value, AuthError> {
        service::validate_lease(&input)?;
        self.identity
            .authenticate(access, Audience::Machine)
            .await?;
        Ok(service::lease_output())
    }
    pub async fn observe(
        &self,
        access: &str,
        observation: HostObservation,
    ) -> Result<Value, AuthError> {
        self.identity
            .authenticate(access, Audience::Machine)
            .await?;
        Ok(service::host_outcome(observation)?)
    }
}
