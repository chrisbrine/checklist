SELECT EXISTS(SELECT FROM checklist.storage_jobs
    WHERE project_id=$1 AND task_id=$2 AND state IN ('queued','pending','running','leased','suspended')
    AND kind<>'ticket_object_delete')
 OR EXISTS (SELECT FROM checklist.storage_jobs j
    JOIN checklist.storage_job_items i ON i.job_id=j.id
    JOIN checklist.object_removal_intents r ON r.object_id=i.object_id AND r.state='admitted'
    WHERE j.project_id=$1 AND j.task_id=$2 AND i.state NOT IN ('removed','already_missing','retained','canceled'))
 OR EXISTS (
    SELECT FROM checklist.deliveries d
    JOIN checklist.messages m ON (m.project_id,m.id)=(d.project_id,d.message_id)
    JOIN checklist.projects p ON p.id=m.project_id
    WHERE m.project_id=$1 AND m.task_id=$2 AND (
        -- A lease can exist before admission changes never_dispatched.
        -- Check every delivery while holding the same project work lock
        -- as the desktop lease writer, including a separate pending note.
        EXISTS (SELECT FROM checklist.worker_jobs j
            WHERE j.kind IN ('delivery','desktop_delivery') AND j.target_id=d.id
              AND j.state<>'complete')
        OR EXISTS (SELECT FROM checklist.worker_jobs j
            WHERE j.kind IN ('delivery','desktop_delivery') AND j.dedupe_key=d.id
              AND (j.state<>'complete' OR d.external_outcome='unknown'))
        -- A live effect with an uncertain outcome always blocks. An imported
        -- receipt cannot have even one locally admitted attempt.
        OR EXISTS (SELECT FROM checklist.delivery_effect_attempts effect
            WHERE (effect.project_id,effect.delivery_id)=(d.project_id,d.id)
              AND (effect.outcome='unknown' OR d.external_outcome='unknown'))
        OR (d.external_outcome='unknown' AND (
            -- Only the automatic sweep of an overdue legacy Done ticket
            -- may leave this quarantined history in place. Missing fields
            -- never establish the import provenance.
            $3::boolean AND d.state='quarantined' AND d.acknowledged_at IS NULL
            AND d.provider_effect_id IS NULL AND d.deduplication_ref IS NULL
            AND d.details->>'id'=d.id AND d.details->>'project_id'=d.project_id
            AND d.details->>'message_id'=d.message_id
            AND d.details->>'recipient_session_id'=d.recipient_session_id
            AND d.details->>'recipient_authorization_generation' ~*
                '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
            AND d.details->>'push_state'=d.push_state
            AND d.details->>'state' IN ('queued','provider_accepted','unavailable')
            AND isfinite(d.created_at) AND (d.updated_at IS NULL OR isfinite(d.updated_at))
            AND GREATEST(d.created_at,d.updated_at) <=
                statement_timestamp() - p.closed_days * interval '24 hours'
        ) IS NOT TRUE)
    ))
 OR EXISTS (SELECT FROM checklist.integration_actions
    WHERE project_id=$1 AND task_id=$2 AND state IN ('pending','leased'))
