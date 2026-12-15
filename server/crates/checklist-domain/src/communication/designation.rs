//! CL-532: the Checklist orchestrator designation's reach outside project grants.

/// The only commands an active designation admits outside the caller's own project
/// grants. `service_info` reports them as the designation's methods.
pub const DESIGNATED_METHODS: [&str; 3] = [
    "human_request_create",
    "orchestrator_designation_apply_answer",
    "message_ack",
];
