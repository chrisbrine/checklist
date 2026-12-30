WITH owned AS MATERIALIZED (
    SELECT c.command_id,c.project_id,c.method,c.state,c.terminal_at,c.semantic_committed
    FROM checklist.commands c
    JOIN LATERAL (
        SELECT p.device_id,p.action,p.project_id
        FROM checklist.owner_proofs p WHERE p.principal=c.principal AND p.incarnation=$3
            AND p.command_id=CASE WHEN pg_input_is_valid(c.command_id,'uuid') THEN c.command_id::uuid END
        ORDER BY p.admitted_at,p.challenge_id LIMIT 1
    ) proof ON proof.device_id=$2 AND proof.action=c.method
        AND proof.project_id IS NOT DISTINCT FROM c.project_id
    WHERE c.principal=$1 AND c.incarnation=$3 AND c.receipt_kind='command'
        AND c.state IN ('accepted','succeeded')
        AND (c.project_id IS NULL OR c.project_id=ANY($4::text[]))
        AND ($5::text IS NULL OR c.project_id=$5)
        AND (c.replay_until IS NULL OR c.replay_until>statement_timestamp() OR c.protected_refcount>0)
), pending AS MATERIALIZED (
    SELECT o.id,o.project_id,o.command_id,o.method,o.state,o.revision,o.created_at
    FROM owned c JOIN checklist.operations o ON o.principal=$1 AND o.command_id=c.command_id
        AND o.project_id IS NOT DISTINCT FROM c.project_id AND o.method=c.method AND o.incarnation=$3
    JOIN checklist.issuer_bindings b ON b.id=$2 AND b.revoked_at IS NULL
    LEFT JOIN checklist.project_grants g ON (g.project_id,g.issuer_id)=(o.project_id,$2)
    WHERE c.state='accepted' AND o.state IN ('queued','running')
        AND (o.project_id IS NULL
             OR (b.kind='browser_reader' AND o.project_id=ANY($4::text[]) AND o.grant_generation=1)
             OR (g.revoked_at IS NULL AND o.grant_generation=g.generation))
), ranked AS (
    SELECT * FROM pending ORDER BY created_at DESC,id DESC LIMIT 20
)
SELECT jsonb_build_object('workspace_version',1,'surface','admission',
    'write_admission',CASE WHEN $6::boolean THEN 'writable' ELSE 'read_only' END,
    'last_change',(SELECT to_jsonb(change) FROM (
        SELECT command_id,project_id,method,terminal_at FROM owned
        WHERE state='succeeded' AND semantic_committed AND terminal_at IS NOT NULL
        ORDER BY terminal_at DESC,command_id DESC LIMIT 1) change),
    'pending_count',(SELECT count(*) FROM pending),
    'pending',COALESCE((SELECT jsonb_agg(to_jsonb(ranked) ORDER BY created_at DESC,id DESC) FROM ranked),'[]'::jsonb))
