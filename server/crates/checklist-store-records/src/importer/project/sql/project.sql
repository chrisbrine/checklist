WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
), fields AS (
    SELECT *,
        '{"archived":false,"key_prefix":"TASK","policy_revision":1,"taxonomy_revision":1,"settings_revision":1,"context_revision":1,"next_number":1}'::jsonb || d AS p,
        CASE WHEN d ? 'ticket_cleanup' THEN d->'ticket_cleanup'
             ELSE '{"closed_days":15,"closed_purge_enabled":true,"done_evidence_enabled":true}'::jsonb
        END AS cleanup
    FROM input
), group_numbers AS (
    SELECT data->>'kind' AS kind, substring(data->>'key' FROM pattern)::numeric AS used
    FROM fields f
    JOIN checklist.move_import_rows r ON r.part='records/records--group.ndjson'
    CROSS JOIN LATERAL (SELECT convert_from(r.line,'UTF8')::jsonb->'body' AS body) g
    CROSS JOIN LATERAL (SELECT g.body->'data' AS data) payload
    CROSS JOIN LATERAL (
        SELECT CASE data->>'kind' WHEN 'epic' THEN '(?i)-E([+]?[0-9]+)$'
                                 WHEN 'triage' THEN '(?i)-T([+]?[0-9]+)$' END AS pattern
    ) marker
    WHERE (NOT f.d ? 'next_epic_number' OR NOT f.d ? 'next_triage_number')
        AND g.body->>'project_id'=f.id
), group_counters AS (
    SELECT kind, (max(used)+1)::bigint AS next
    FROM group_numbers WHERE used BETWEEN 1 AND 9223372036854775807 GROUP BY kind
)
, saved AS (
    INSERT INTO checklist.projects (id,revision,storage_order,name,key_prefix,archived,agent_rule_changes,
        policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,closed_purge_enabled,
        done_evidence_enabled,next_ticket_number,next_epic_number,next_triage_number,created_at,updated_at,details)
    SELECT id,revision,ord,d->>'name',
        CASE WHEN jsonb_typeof(p->'key_prefix')='string' THEN p->>'key_prefix' END,
        (p->'archived')::boolean,
        CASE WHEN NOT d ? 'policy' OR jsonb_typeof(d->'policy')='object' THEN
            ('{"agent_rule_changes":"allowed"}'::jsonb || coalesce(d->'policy','{}'::jsonb))->>'agent_rule_changes' END,
        (p->>'policy_revision')::bigint,(p->>'taxonomy_revision')::bigint,
        (p->>'settings_revision')::bigint,(p->>'context_revision')::bigint,
        CASE WHEN jsonb_typeof(cleanup->'closed_days')='number' THEN (cleanup->>'closed_days')::integer END,
        (cleanup->'closed_purge_enabled')::boolean,
        (cleanup->'done_evidence_enabled')::boolean,
        CASE WHEN (p->>'next_number')::bigint>0 THEN (p->>'next_number')::bigint END,
        CASE WHEN NOT d ? 'next_epic_number' THEN coalesce((SELECT next FROM group_counters WHERE kind='epic'),1)
             WHEN (d->>'next_epic_number')::bigint>0 THEN (d->>'next_epic_number')::bigint END,
        CASE WHEN NOT d ? 'next_triage_number' THEN coalesce((SELECT next FROM group_counters WHERE kind='triage'),1)
             WHEN (d->>'next_triage_number')::bigint>0 THEN (d->>'next_triage_number')::bigint END,
        (d->>'created_at')::timestamptz,(d->>'updated_at')::timestamptz,
        d #- '{policy,assistant_relay_grants}' #- '{policy,coordinator_session_id}'
    FROM fields
    WHERE id=project AND cleanup - ARRAY['closed_days','closed_purge_enabled','done_evidence_enabled']='{}'::jsonb
    RETURNING id
), removal AS (
    INSERT INTO checklist.project_removal_fences (project_id) SELECT id FROM saved
)
INSERT INTO checklist.project_work_fences (project_id) SELECT id FROM saved
