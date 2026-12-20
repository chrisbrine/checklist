-- One interrupted upload under service authority (CL-784): the issuer's live authority is
-- not required, but the commit operation must still be interrupted and unreplayed, and both
-- rows this incarnation's. A command commits at most one upload, so the command binds the
-- operation to this upload.
SELECT u.object_id, u.principal::text, o.object_series_id, o.object_version::bigint AS version,
    o.ticket_id::text AS ticket, u.ticket_revision::bigint AS ticket_revision,
    u.previous_object_id, u.commit_command_id, u.staging_key, o.bucket, o.object_key,
    o.size::bigint AS size, o.sha256::bytea AS sha256, u.expires_at, o.kind, o.display_name,
    u.expires_at <= clock_timestamp() AS expired, u.state,
    b.kind = 'owner_device' AS owner, op.id AS operation_id, op.method,
    op.intent->>'description' AS description
FROM checklist.uploads u
JOIN checklist.objects o ON o.id = u.object_id
JOIN checklist.issuer_bindings b ON b.id = u.issuer_id
JOIN checklist.operations op ON op.principal = u.principal
    AND op.command_id = u.commit_command_id::text
JOIN checklist.installation n ON n.singleton AND n.incarnation = op.incarnation
    AND n.incarnation = u.incarnation
WHERE u.id = $1 AND o.project_id = $2 AND u.state IN ('copying', 'copy_dispatched')
  AND u.staging_version IS NULL AND o.provider_version IS NULL
  AND o.bucket_role = 'managed' AND o.state = 'verifying'
  AND op.recoverable AND op.state = 'failed'
  AND op.method IN ('upload_commit', 'attachment_add', 'review_evidence_add')
  AND op.terminal_at <= clock_timestamp() - make_interval(secs => $3)
