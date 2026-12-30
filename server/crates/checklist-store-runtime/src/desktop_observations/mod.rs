//! Native desktop observation, lease, delivery and hint operations.

pub use crate::identity::IdentityService as HintIdentity;
pub use checklist_store_identity_service::desktop_observations::{
    ClaudeStatus, DeliveryHint, DeliveryResult, DesktopProvider, FailedObservationWrite, Followup,
    HintAuthority, HintPage, HintScope, LeaseAction, Observation, ObservationFailureReceipt,
    OpenOutcome, ProcessProof, RegistryProof, RelayResult, Target,
};
