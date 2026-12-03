CREATE TEMP TABLE move_generations ON COMMIT DROP AS
WITH source_rows AS MATERIALIZED (
    SELECT part, convert_from(line,'UTF8')::jsonb->'body'->'data' AS d
    FROM checklist.move_import_rows
    WHERE part IN (
        'records/records--session.ndjson', 'records/records--attempt.ndjson',
        'records/records--delivery.ndjson', 'records/records--request.ndjson',
        'records/records--handoff.ndjson', 'records/records--delegation.ndjson',
        'records/records--task_session.ndjson', 'records/records--group.ndjson',
        'records/records--conversation.ndjson'
    )
), observed AS (
    SELECT d->>'id' AS session, d->>'authorization_generation' AS source
        FROM source_rows WHERE part='records/records--session.ndjson'
    UNION
    SELECT d->>'session_id', d->>'session_authorization_generation'
        FROM source_rows WHERE part IN ('records/records--attempt.ndjson','records/records--task_session.ndjson')
    UNION
    SELECT d->>'recipient_session_id', d->>'recipient_authorization_generation'
        FROM source_rows WHERE part='records/records--delivery.ndjson'
    UNION
    SELECT d->>'requester_session_id', d->>'requester_authorization_generation'
        FROM source_rows WHERE part='records/records--request.ndjson'
    UNION
    SELECT d->>'target_session_id', d->>'target_generation'
        FROM source_rows WHERE part IN ('records/records--handoff.ndjson','records/records--delegation.ndjson')
    UNION
    SELECT o->>'session_id', o->>'session_authorization_generation'
        FROM source_rows CROSS JOIN LATERAL jsonb_array_elements(
            coalesce(nullif(d->'orchestration_history','null'::jsonb),'[]'::jsonb)
                || jsonb_build_array(d->'orchestration')
        ) o WHERE part='records/records--group.ndjson'
    UNION
    SELECT e.d->>'session_id', e.d->>'session_authorization_generation'
        FROM checklist.move_import_rows r
        CROSS JOIN LATERAL (SELECT convert_from(r.line,'UTF8')::jsonb->'body' AS body) source
        CROSS JOIN LATERAL (SELECT source.body#>'{data,orchestration}' AS d) e
        WHERE r.part='records/events--events.ndjson'
            AND source.body->>'kind' IN ('triage_orchestration_start','triage_orchestration_checkpoint',
                'triage_orchestration_finish','triage_orchestration_takeover','triage_orchestration_resume',
                'triage_orchestration_rebound','triage_orchestration_taken_over')
    UNION
    SELECT g.key,g.value FROM source_rows
        CROSS JOIN LATERAL jsonb_each_text(
            coalesce(nullif(d->'participant_generations','null'::jsonb),'{}'::jsonb)
        ) g
        WHERE part='records/records--conversation.ndjson'
)
SELECT session COLLATE "C" AS session, source COLLATE "C" AS source,
       1 + row_number() OVER (PARTITION BY session COLLATE "C" ORDER BY source COLLATE "C") AS mapped
FROM observed WHERE session IS NOT NULL AND source IS NOT NULL;

CREATE UNIQUE INDEX ON move_generations(session,source);
