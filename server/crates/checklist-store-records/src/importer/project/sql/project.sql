WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
, saved AS (
    INSERT INTO checklist.projects (id,revision,storage_order,name,key_prefix,archived,agent_rule_changes,
        policy_revision,taxonomy_revision,settings_revision,context_revision,closed_days,closed_purge_enabled,
        done_evidence_enabled,next_ticket_number,next_epic_number,next_triage_number,created_at,updated_at,details)
    SELECT id,revision,ord,d->>'name',d->>'key_prefix',coalesce((d->>'archived')::boolean,false),
        coalesce(d->'policy'->>'agent_rule_changes','owner_only'),
        (d->>'policy_revision')::bigint,(d->>'taxonomy_revision')::bigint,
        (d->>'settings_revision')::bigint,(d->>'context_revision')::bigint,
        coalesce((d->'ticket_cleanup'->>'closed_days')::integer,30),
        coalesce((d->'ticket_cleanup'->>'closed_purge_enabled')::boolean,false),
        coalesce((d->'ticket_cleanup'->>'done_evidence_enabled')::boolean,false),
        (d->>'next_number')::bigint,(d->>'next_epic_number')::bigint,(d->>'next_triage_number')::bigint,
        (d->>'created_at')::timestamptz,(d->>'updated_at')::timestamptz,
        d #- '{policy,assistant_relay_grants}' #- '{policy,coordinator_session_id}'
    FROM input WHERE id=project RETURNING id
), removal AS (
    INSERT INTO checklist.project_removal_fences (project_id) SELECT id FROM saved
)
INSERT INTO checklist.project_work_fences (project_id) SELECT id FROM saved
