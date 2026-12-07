WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
, conversation AS (
    INSERT INTO checklist.conversations (project_id,id,revision,owner_participant,created_at,details)
    SELECT project,id,revision,coalesce(d->'owner_participant','false'::jsonb)::boolean,
        (d->>'created_at')::timestamptz,d FROM input RETURNING project_id,id
), participants AS (
    INSERT INTO checklist.conversation_participants (project_id,conversation_id,session_id,generation)
    SELECT c.project_id,c.id,s.id,
        (SELECT mapped FROM pg_temp.move_generations WHERE session=s.id
            AND source=i.d->'participant_generations'->>s.id)
    FROM conversation c CROSS JOIN input i
    CROSS JOIN LATERAL jsonb_array_elements_text(i.d->'participant_session_ids') p
    JOIN checklist.sessions s ON s.id=p
)
SELECT id FROM conversation
