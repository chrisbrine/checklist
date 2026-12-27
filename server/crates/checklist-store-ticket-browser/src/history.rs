use crate::{
    PageWindow,
    facets::{ticket_rows, typed_row},
};
use checklist_domain::protocol::dto::History;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

const HISTORY_SQL: &str = concat!(
    "WITH combined AS (
       SELECT e.id,e.occurred_at,'event' AS kind,e.kind AS event,
         COALESCE(e.payload->>'actor_display',CASE WHEN e.owner_proof_id IS NOT NULL THEN 'Owner' ELSE e.actor END) actor,
         COALESCE(e.payload->>'origin','service') origin,COALESCE(e.payload->>'reason','') body,
         NULL::text delivery_state
       FROM checklist.events e WHERE e.project_id=$1 AND e.entity_id=$2
         AND e.occurred_at >= (SELECT created_at FROM checklist.tickets WHERE project_id=$1 AND id=$2)
         AND e.entity_kind IN ('task','ticket') AND e.visibility IN ('project','owner')
       UNION ALL
       SELECT m.id,m.created_at,'message',m.kind,CASE m.author_kind
           WHEN 'owner' THEN 'Owner' WHEN 'system' THEN 'Checklist'
           ELSE COALESCE(m.details->>'author_display',s.details->>'label','Agent') END,
         CASE m.origin WHEN 'owner_verified' THEN 'human_ui' ELSE m.origin END,m.body,
         CASE WHEN m.pickup_pending THEN 'saved_for_pickup' END
       FROM checklist.messages m LEFT JOIN checklist.conversations c ON (c.project_id,c.id)=(m.project_id,m.conversation_id)
       LEFT JOIN checklist.sessions s ON s.id=m.author_session_id
       WHERE m.project_id=$1 AND m.task_id=$2 AND (",
    include_str!("../../checklist-store-core/src/visible_note.sql"),
    ")
    )
    SELECT jsonb_build_object('id',id,'project_id',$1::text,'task_id',$2::text,'kind',kind,'event',event,
      'actor',actor,'origin',origin,'occurred_at',occurred_at,'text_preview',left(body,2048),
      'truncated',length(body)>2048,'delivery_state',delivery_state)
    FROM combined ORDER BY occurred_at DESC,kind,id LIMIT $3 OFFSET $4"
);

pub async fn ticket_history(
    db: &mut PgConnection,
    project: &str,
    task: &str,
    window: &PageWindow,
) -> Result<Vec<Value>, Error> {
    let mut rows = ticket_rows(db, project, task, window, HISTORY_SQL).await?;
    hydrate_message_semantics(db, project, &mut rows).await?;
    rows.into_iter().map(typed_row::<History>).collect()
}

async fn hydrate_message_semantics(
    db: &mut PgConnection,
    project: &str,
    rows: &mut [Value],
) -> Result<(), Error> {
    let ids: Vec<String> = rows
        .iter()
        .filter(|row| row["kind"] == "message")
        .filter_map(|row| row["id"].as_str().map(str::to_owned))
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    type MessageMetaRow = (String, Option<String>, Option<String>, Option<String>);
    let meta: Vec<MessageMetaRow> = sqlx::query_as(
        "SELECT id::text, details->>'purpose', details->>'action_requested',
                details->'expected_response'->>'state'
         FROM checklist.messages WHERE project_id=$1 AND id=ANY($2::text[])",
    )
    .bind(project)
    .bind(&ids)
    .fetch_all(db)
    .await?;
    let by_id: BTreeMap<_, _> = meta
        .into_iter()
        .map(|(id, purpose, action, resp)| (id, (purpose, action, resp)))
        .collect();
    for row in rows.iter_mut() {
        if row["kind"] != "message" {
            continue;
        }
        let Some(id) = row["id"].as_str() else {
            continue;
        };
        let Some((purpose, action, resp)) = by_id.get(id) else {
            continue;
        };
        if let Some(p) = purpose {
            row["purpose"] = json!(p);
        }
        if let Some(a) = action {
            row["action_requested"] = json!(a);
        }
        if let Some(r) = resp {
            row["expected_response_state"] = json!(r);
        }
    }
    Ok(())
}
