use super::*;
use checklist_store_project_service::projects::ticket_page::owner_visible_message;

pub(in crate::browser::rich) async fn history(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    window: &Window,
) -> Result<Vec<Value>, Error> {
    let query = format!(
        "WITH combined AS (
           SELECT e.id,e.occurred_at,'event' AS kind,e.kind AS event,
             COALESCE(e.payload->>'actor_display',CASE WHEN e.owner_proof_id IS NOT NULL THEN 'Owner' ELSE e.actor END) actor,
             COALESCE(e.payload->>'origin','service') origin,COALESCE(e.payload->>'reason','') body,
             NULL::text delivery_state
           FROM checklist.events e WHERE e.project_id=$1 AND e.entity_id=$2
             AND e.entity_kind IN ('task','ticket') AND e.visibility IN ('project','owner')
           UNION ALL
           SELECT m.id,m.created_at,'message',m.kind,CASE m.author_kind
               WHEN 'owner' THEN 'Owner' WHEN 'system' THEN 'Checklist'
               ELSE COALESCE(m.details->>'author_display',s.details->>'label','Agent') END,
             CASE m.origin WHEN 'owner_verified' THEN 'human_ui' ELSE m.origin END,m.body,
             CASE WHEN m.pickup_pending THEN 'saved_for_pickup' END
           FROM checklist.messages m LEFT JOIN checklist.conversations c ON (c.project_id,c.id)=(m.project_id,m.conversation_id)
           LEFT JOIN checklist.sessions s ON s.id=m.author_session_id
           WHERE m.project_id=$1 AND m.task_id=$2 AND {}
             AND {}
        )
        SELECT jsonb_build_object('id',id,'project_id',$1::text,'task_id',$2::text,'kind',kind,'event',event,
          'actor',actor,'origin',origin,'occurred_at',occurred_at,'text_preview',left(body,2048),
          'truncated',length(body)>2048,'delivery_state',delivery_state)
        FROM combined ORDER BY occurred_at DESC,kind,id LIMIT $3 OFFSET $4",
        owner_visible_message(),
        include_str!("../../../../../checklist-store-core/src/browser_history_message.sql")
    );
    let rows = pages::ticket_rows(db, scope, window, sqlx::AssertSqlSafe(query)).await?;
    rows.into_iter().map(|row| typed!(History, row)).collect()
}
