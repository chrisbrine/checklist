//! Compatibility exports for existing Checklist API clients.

pub use checklist_api_http::{
    activity, agents, authority, backup_records, base, communication, desktop_observations, health,
    host_attestation, identity, media_authoring, media_decisions, media_intake, native_handoff,
    object_retention, object_routes, owner_inbox, owner_settings_slice, project_transfer, projects,
    retention_records, review, source_capture, tickets, triages,
};
pub use checklist_api_registry::registry;
