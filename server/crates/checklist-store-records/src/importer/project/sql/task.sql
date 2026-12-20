WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
, ticket AS (
    INSERT INTO checklist.tickets (project_id,id,key,revision,epic_id,status_id,current_manifest_id,title,brief,kind,
        readiness,priority,sort_order,storage_order,assigned_session_id,assigned_owner,archived,trashed,purged,
        created_at,updated_at,closed_at,close_activity_at,purged_at,details)
    SELECT project,id,d->>'key',revision,d->>'epic_id',d->>'status_id',d->>'current_manifest_id',
        d->>'title',d->>'brief',
        CASE WHEN jsonb_typeof(d->'kind')='string' THEN d->>'kind'
             WHEN (NOT d ? 'kind' OR jsonb_typeof(d->'kind')='null')
                  AND NOT coalesce(d->'purged','false'::jsonb)::boolean THEN 'work' END,
        CASE WHEN jsonb_typeof(d->'readiness')='string' THEN d->>'readiness'
             WHEN NOT d ? 'readiness' AND NOT coalesce(d->'purged','false'::jsonb)::boolean THEN 'draft' END,
        CASE WHEN jsonb_typeof(d->'priority')='string' THEN d->>'priority'
             WHEN (NOT d ? 'priority' OR jsonb_typeof(d->'priority')='null')
                  AND NOT coalesce(d->'purged','false'::jsonb)::boolean THEN 'normal' END,
        (d->>'sort_order')::bigint,ord,
        CASE WHEN d->'planned_assignee'->>'kind'='agent' THEN d->'planned_assignee'->>'session_id' END,
        COALESCE(d->'planned_assignee'->>'kind' IN ('human','owner'),d->>'planned_assignee'='human',false),
        coalesce(d->'archived','false'::jsonb)::boolean,coalesce(d->'trashed','false'::jsonb)::boolean,
        coalesce(d->'purged','false'::jsonb)::boolean,(d->>'created_at')::timestamptz,(d->>'updated_at')::timestamptz,
        (d->>'closed_at')::timestamptz,(d->>'close_activity_at')::timestamptz,(d->>'purged_at')::timestamptz,
        d - 'active_attempt_id'
    FROM input RETURNING project_id,id
), tags AS (
    INSERT INTO checklist.ticket_tags (project_id,ticket_id,tag_id)
    SELECT t.project_id,t.id,tag
    FROM ticket t CROSS JOIN input i
    CROSS JOIN LATERAL jsonb_array_elements_text(i.d->'tag_ids') tag
)
SELECT id FROM ticket
