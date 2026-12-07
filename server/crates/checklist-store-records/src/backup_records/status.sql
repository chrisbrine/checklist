WITH verified AS MATERIALIZED (
    SELECT g.id,g.created_at,g.verified_at,g.logical_bytes
    FROM checklist.backup_generations g JOIN checklist.objects m
        ON m.id=g.manifest_object AND m.sha256=g.manifest_sha256
    WHERE g.state='complete' AND g.verified_at IS NOT NULL
        AND m.bucket_role='operator_recovery' AND m.state='available'
)
SELECT jsonb_strip_nulls(jsonb_build_object(
    'last_verified_backup',(
        SELECT jsonb_build_object('backup_id',id,'verified_at',verified_at)
        FROM verified ORDER BY created_at DESC,id COLLATE "C" LIMIT 1),
    'last_verified_rehearsal',(
        SELECT jsonb_build_object('verified_at',o.terminal_at,'status','verified')
        FROM checklist.operations o JOIN checklist.installation i ON i.incarnation=o.incarnation
        JOIN checklist.owner_proofs p ON p.challenge_id::text=o.intent->>'owner_proof_id'
            AND p.command_id::text=o.command_id AND p.principal=o.principal AND p.incarnation=i.incarnation
            AND p.action='restore_preview' AND p.project_id IS NULL
        WHERE o.method='restore_preview' AND o.state='succeeded' AND o.project_id IS NULL
        ORDER BY o.terminal_at DESC,o.id LIMIT 1),
    'managed_bytes',(SELECT coalesce(sum(size),0) FROM checklist.objects WHERE bucket_role='managed' AND state='available'),
    'retained_bytes',(SELECT CASE WHEN count(*)=count(logical_bytes) THEN coalesce(sum(logical_bytes),0) END FROM verified)
)) || jsonb_build_object('latest',(
    SELECT jsonb_build_object('backup_id',id,'state',state,'revision',revision,'verified_at',verified_at,
        'failure_code',details->'failure_code','attention_dismissed_at',details->'attention_dismissed_at')
    FROM checklist.backup_generations WHERE state IN ('incomplete','complete')
    ORDER BY created_at DESC,id DESC LIMIT 1))
