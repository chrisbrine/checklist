use super::{METHOD, START_UNAVAILABLE};
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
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

pub fn validate_lease(input: &LeaseRequest) -> Result<(), Error> {
    if input.kind != METHOD {
        return Err(Error::InvalidInput);
    }
    Ok(())
}
pub fn lease_output() -> Value {
    json!({"jobs":[]})
}
pub fn host_outcome(observation: HostObservation) -> Result<Value, Error> {
    match observation {
        HostObservation::Authorize { .. } => {
            Ok(json!({"state":"refused", "code":START_UNAVAILABLE}))
        }
        HostObservation::Result { .. } => Err(Error::EffectRequiresReconciliation),
        HostObservation::Verified { .. } => Err(Error::Unauthorized),
    }
}
