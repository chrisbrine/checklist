//! Scoped agent read query for a ticket-bound Human Request (CL-709).

use super::*;
use std::sync::OnceLock;

pub(super) const REQUEST_VIEW_COMMON: &str = "'revision',r.revision,'form_revision',r.form_revision,
    'state',r.state,'blocking',r.blocking,'requester',r.requester_label,
    'requester_session_id',r.requester_session_id,
    'requester_authorization_generation',r.requester_generation::text,
    'target_sha256',CASE WHEN r.target_digest IS NULL THEN NULL ELSE encode(r.target_digest,'hex') END,
    'created_at',r.created_at,'responses',COALESCE((
       SELECT jsonb_agg(rr.payload || jsonb_build_object('id',rr.id,'form_revision',rr.form_revision,
            'origin',CASE WHEN rr.origin IN ('owner_verified','legacy_human') THEN 'human_ui' ELSE 'historical' END,
            'created_at',rr.created_at)
         ORDER BY rr.created_at,rr.id) FROM checklist.request_responses rr
          WHERE rr.project_id=r.project_id AND rr.request_id=r.id),'[]'::jsonb)";

static AGENT_VIEW_SQL: OnceLock<String> = OnceLock::new();

fn agent_view_sql() -> &'static str {
    AGENT_VIEW_SQL.get_or_init(|| {
        format!(
            "SELECT r.form || r.details || jsonb_build_object(
                'id',r.id,'project_id',r.project_id,'task_id',r.task_id,'task_key',t.key,{REQUEST_VIEW_COMMON})
             FROM checklist.human_requests r
             JOIN checklist.tickets t ON t.project_id=r.project_id AND t.id=r.task_id
             WHERE r.project_id=$1 AND r.id=$2 AND NOT t.trashed AND NOT t.purged"
        )
    })
}

/// Read a single ticket-bound Human Request for an authorized project agent.
/// Excludes ticketless owner host diagnostics and requests on trashed or purged tickets.
pub(in crate::communication) async fn agent_view(
    db: &mut PgConnection,
    project: &str,
    request: &str,
) -> Result<Value, Fault> {
    sqlx::query_scalar(agent_view_sql())
        .bind(project)
        .bind(request)
        .fetch_optional(db)
        .await?
        .ok_or_else(|| Fault::code("NOT_FOUND"))
}
