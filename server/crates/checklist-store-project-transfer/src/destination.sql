-- Compact one stable, scoped observation. Hash each row before aggregating.
-- The receipt's own post-digest and import event are excluded from rollback's
-- comparison. Other imports advance the project and contribute structural rows.
WITH scoped(family, body) AS (
    SELECT 'projects', to_jsonb(r) FROM checklist.projects r WHERE id=$1
    UNION ALL SELECT 'statuses', to_jsonb(r) FROM checklist.statuses r WHERE project_id=$1
    UNION ALL SELECT 'tags', to_jsonb(r) FROM checklist.tags r WHERE project_id=$1
    UNION ALL SELECT 'epics', to_jsonb(r) FROM checklist.epics r WHERE project_id=$1
    UNION ALL SELECT 'triages', to_jsonb(r) FROM checklist.triages r WHERE project_id=$1
    UNION ALL SELECT 'tickets', to_jsonb(r) FROM checklist.tickets r WHERE project_id=$1
    UNION ALL SELECT 'ticket_tags', to_jsonb(r) FROM checklist.ticket_tags r WHERE project_id=$1
    UNION ALL SELECT 'relations', to_jsonb(r) FROM checklist.relations r WHERE project_id=$1
    UNION ALL SELECT 'triage_memberships', to_jsonb(r) FROM checklist.triage_memberships r WHERE project_id=$1
    UNION ALL SELECT 'triage_orchestrations', to_jsonb(r) FROM checklist.triage_orchestrations r WHERE project_id=$1
    UNION ALL SELECT 'attempts', to_jsonb(r) FROM checklist.attempts r WHERE project_id=$1
    UNION ALL SELECT 'historical_file_scopes', to_jsonb(r) FROM checklist.historical_file_scopes r WHERE project_id=$1
    UNION ALL SELECT 'manifests', to_jsonb(r) FROM checklist.manifests r WHERE project_id=$1
    UNION ALL SELECT 'manifest_contributors', to_jsonb(r) FROM checklist.manifest_contributors r WHERE project_id=$1
    UNION ALL SELECT 'review_requests', to_jsonb(r) FROM checklist.review_requests r WHERE project_id=$1
    UNION ALL SELECT 'reviews', to_jsonb(r) FROM checklist.reviews r WHERE project_id=$1
    UNION ALL SELECT 'findings', to_jsonb(r) FROM checklist.findings r WHERE project_id=$1
    UNION ALL SELECT 'human_requests', to_jsonb(r) FROM checklist.human_requests r WHERE project_id=$1
    UNION ALL SELECT 'request_responses', to_jsonb(r) FROM checklist.request_responses r WHERE project_id=$1
    UNION ALL SELECT 'direction_dispositions', to_jsonb(r) FROM checklist.direction_dispositions r WHERE project_id=$1
    UNION ALL SELECT 'conversations', to_jsonb(r) FROM checklist.conversations r WHERE project_id=$1
    UNION ALL SELECT 'conversation_participants', to_jsonb(r) FROM checklist.conversation_participants r WHERE project_id=$1
    UNION ALL SELECT 'messages', to_jsonb(r) FROM checklist.messages r WHERE project_id=$1
    UNION ALL SELECT 'handoffs', to_jsonb(r) FROM checklist.handoffs r WHERE project_id=$1
    UNION ALL SELECT 'deliveries', to_jsonb(r) FROM checklist.deliveries r WHERE project_id=$1
    UNION ALL SELECT 'attachments', to_jsonb(r) FROM checklist.attachments r WHERE project_id=$1
    UNION ALL SELECT 'objects', to_jsonb(r) FROM checklist.objects r WHERE project_id=$1
    UNION ALL SELECT 'object_references', to_jsonb(r) FROM checklist.object_references r WHERE project_id=$1
    UNION ALL SELECT 'storage_holds', to_jsonb(r) FROM checklist.storage_holds r WHERE project_id=$1
    UNION ALL SELECT 'project_revisions', to_jsonb(r) FROM checklist.project_revisions r WHERE project_id=$1
    UNION ALL SELECT 'batches', to_jsonb(r) FROM checklist.batches r WHERE project_id=$1
    UNION ALL SELECT 'batch_members', to_jsonb(r) FROM checklist.batch_members r WHERE project_id=$1
    UNION ALL SELECT 'workflow_records', to_jsonb(r) FROM checklist.workflow_records r WHERE project_id=$1 AND family<>'import_receipt'
    UNION ALL SELECT 'import_records', to_jsonb(r) FROM checklist.import_records r WHERE project_id=$1
    UNION ALL SELECT 'media_records', to_jsonb(r) FROM checklist.media_records r WHERE project_id=$1
    UNION ALL SELECT 'storage_jobs', to_jsonb(r) FROM checklist.storage_jobs r WHERE project_id=$1
    UNION ALL SELECT 'cleanup_previews', to_jsonb(r) FROM checklist.cleanup_previews r WHERE project_id=$1
    UNION ALL SELECT 'events', to_jsonb(r) FROM checklist.events r
        WHERE project_id=$1 AND id IS DISTINCT FROM $2::text COLLATE "C"
), hashes AS (
    SELECT family, encode(sha256(convert_to(body::text,'UTF8')),'hex') AS digest
    FROM scoped
)
SELECT encode(sha256(convert_to(COALESCE(string_agg(family||':'||digest,',' ORDER BY family,digest),''),
    'UTF8')),'hex') FROM hashes
