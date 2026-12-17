//! Read-only host delivery capability inspection for recipient preview (CL-648).

use checklist_domain::communication::message_semantics::DeliveryCapability;
use checklist_store_projects::Fault;
use sqlx::PgConnection;
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
pub struct RecipientCapability {
    pub provider: String,
    pub capability: DeliveryCapability,
    pub reason: &'static str,
}

#[derive(sqlx::FromRow)]
struct CapabilityRow {
    session_id: String,
    provider: String,
    state: String,
    ended: bool,
    is_subagent: bool,
    has_native_thread: bool,
    binding_scope: Option<String>,
    has_worker_role: bool,
    machine_supports_provider: bool,
    has_broker_binding: bool,
    revoked: bool,
}

/// Inspect the current live delivery capability for a bounded set of session IDs.
/// Read-only: starts no turn and modifies no state.
pub async fn session_capabilities(
    db: &mut PgConnection,
    session_ids: &[String],
) -> Result<BTreeMap<String, RecipientCapability>, Fault> {
    if session_ids.is_empty() {
        return Ok(BTreeMap::new());
    }
    let rows: Vec<CapabilityRow> = sqlx::query_as(
        "SELECT s.id::text AS session_id, s.provider, s.state,
                s.ended_at IS NOT NULL AS ended,
                (s.parent_session_id IS NOT NULL OR s.native_subagent_id IS NOT NULL) AS is_subagent,
                (s.native_installation IS NOT NULL AND s.native_conversation_id IS NOT NULL) AS has_native_thread,
                bw.binding_scope,
                COALESCE(b.attestation->'roles' ? 'worker', false) AS has_worker_role,
                COALESCE(m.providers ? s.provider, false) AS machine_supports_provider,
                b.session_id IS NOT NULL AS has_broker_binding,
                COALESCE(i.revoked_at IS NOT NULL, false) AS revoked
         FROM checklist.sessions s
         LEFT JOIN checklist.issuer_bindings i ON i.id=s.id AND i.kind='agent_session'
         LEFT JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
         LEFT JOIN checklist.workspace_grants bw
           ON bw.id=b.workspace_id AND bw.revision=b.workspace_revision AND bw.revoked_at IS NULL
         LEFT JOIN checklist.identity_machines m ON m.issuer_id=s.machine_id
         WHERE s.id=ANY($1::text[])",
    )
    .bind(session_ids)
    .fetch_all(db)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let (capability, reason) = classify(&row);
            (
                row.session_id,
                RecipientCapability {
                    provider: row.provider,
                    capability,
                    reason,
                },
            )
        })
        .collect())
}

fn classify(row: &CapabilityRow) -> (DeliveryCapability, &'static str) {
    if row.revoked || row.ended || !matches!(row.state.as_str(), "active" | "connected") {
        return (
            DeliveryCapability::Unavailable,
            "Session is ended, inactive, or revoked.",
        );
    }
    if !row.has_broker_binding {
        return (
            DeliveryCapability::Unknown,
            "Host relay binding is unknown; authenticated MCP pickup remains authoritative.",
        );
    }
    if row.is_subagent {
        return (
            DeliveryCapability::PickupOnly,
            "Subagent session uses authenticated MCP pickup.",
        );
    }
    let eligible_native =
        row.has_native_thread && row.has_worker_role && row.machine_supports_provider;
    classify_native_scope(row.binding_scope.as_deref(), eligible_native)
}

fn classify_native_scope(
    scope: Option<&str>,
    eligible_native: bool,
) -> (DeliveryCapability, &'static str) {
    match scope {
        Some("claude_container" | "gemini_container") if eligible_native => (
            DeliveryCapability::NativeNotificationPossible,
            "Container relay wake route may notify this conversation; MCP pickup remains authoritative.",
        ),
        Some("claude_desktop" | "codex_desktop") if eligible_native => (
            DeliveryCapability::NativeNotificationPossible,
            "Desktop host relay route may notify this session; MCP pickup remains authoritative.",
        ),
        Some("codex_container") => (
            DeliveryCapability::PickupOnly,
            "Codex container session uses authenticated MCP pickup; no verified wake route.",
        ),
        _ => (
            DeliveryCapability::PickupOnly,
            "Available through authenticated MCP pickup.",
        ),
    }
}
