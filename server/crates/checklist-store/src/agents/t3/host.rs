use super::{METHOD, START_UNAVAILABLE, T3};
use crate::{Error, identity::AuthError};
use checklist_domain::identity::{Audience, Digest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseRequest {
    kind: String,
}

#[derive(Deserialize)]
#[serde(tag = "kind", deny_unknown_fields)]
pub enum HostObservation {
    #[serde(rename = "t3_thread_start_authorize")]
    Authorize {
        lease: LeaseAddress,
        binding_digest: Digest,
    },
    #[serde(rename = "t3_thread_start_result")]
    Result {
        lease: LeaseAddress,
        binding_digest: Digest,
        outcome: HostOutcome,
    },
    #[serde(rename = "t3_thread_verified")]
    Verified {
        lease: LeaseAddress,
        binding_digest: Digest,
        thread_id: String,
        t3_project_id: String,
        environment_id: String,
        provider_instance_id: String,
        model: String,
        link: Option<String>,
    },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LeaseAddress {
    pub operation_id: Uuid,
    pub job_id: Uuid,
    pub lease_owner: Uuid,
    pub lease_epoch: String,
    pub machine_generation: String,
}

#[derive(Deserialize)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostOutcome {
    Started {
        thread_id: String,
        t3_project_id: String,
    },
    Refused {
        reason: Reason,
    },
    Unavailable {
        reason: Reason,
    },
    Unknown {
        reason: Reason,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    TargetChanged,
    LaunchFenceUnavailable,
    CliUnavailable,
    CliVersionUnsupported,
    LaunchUnavailable,
    LaunchOutcomeUnknown,
    LaunchResultInvalid,
}

impl T3 {
    pub async fn lease(&self, access: &str, input: LeaseRequest) -> Result<Value, AuthError> {
        if input.kind != METHOD {
            return Err(Error::InvalidInput.into());
        }
        self.identity
            .authenticate(access, Audience::Machine)
            .await?;
        Ok(json!({"jobs":[]}))
    }

    pub async fn observe(
        &self,
        access: &str,
        observation: HostObservation,
    ) -> Result<Value, AuthError> {
        self.identity
            .authenticate(access, Audience::Machine)
            .await?;
        match observation {
            HostObservation::Authorize { .. } => {
                Ok(json!({"state":"refused", "code":START_UNAVAILABLE}))
            }
            HostObservation::Result { .. } => Err(Error::EffectRequiresReconciliation.into()),
            HostObservation::Verified { .. } => Err(Error::Unauthorized.into()),
        }
    }
}
