, checked AS MATERIALIZED (
    SELECT t.principal, t.command_id, t.protected_refcount > 0 AS protected,
           t.payload_id, t.payload_bytes,
           (
             (t.receipt_kind = 'operation_error'
              OR t.method = 'import_preview'
              OR COALESCE(t.payload_bytes, octet_length(t.result::text)) > 4194304)
             AND EXISTS (
               SELECT FROM (SELECT 1) AS once
               LEFT JOIN LATERAL (
                 SELECT o.id, o.removal_scope, o.project_id
                 FROM checklist.operations o
                 WHERE (o.principal, o.error_command_id) = (t.principal, t.command_id)
                 OFFSET 0
               ) slot ON true
               LEFT JOIN LATERAL (
                 SELECT o.id, o.removal_scope, o.project_id, o.method, o.intent_digest, o.legacy_intent_digest
                 FROM checklist.operations o
                 WHERE (o.principal, o.command_id) = (t.principal, t.command_id)
                 OFFSET 0
               ) canonical ON true
               WHERE (
                 t.receipt_kind = 'operation_error'
                 OR t.method = 'import_preview'
                 OR ((canonical.id IS NOT NULL OR COALESCE(t.method, '') = ANY(ARRAY[
                     'backup_create','restore_create','restore_preview','backup_prune_preview','backup_prune',
                     'backup_incomplete_preview','backup_incomplete_retire','import_commit','import_rollback',
                     'export_project','media_intake_preview','media_round_delete','task_purge','task_purge_preview'
                 ])) AND COALESCE(t.payload_bytes, octet_length(t.result::text)) > 4194304)
               ) AND CASE
                 WHEN slot.id IS NOT NULL THEN slot.removal_scope = 'store' OR slot.project_id = $1
                 WHEN canonical.id IS NOT NULL AND t.receipt_kind = 'command'
                      AND canonical.method = t.method
                      AND canonical.project_id IS NOT DISTINCT FROM t.project_id
                      AND ((canonical.intent_digest IS NOT NULL AND canonical.intent_digest = t.digest)
                         OR (canonical.legacy_intent_digest IS NOT NULL AND canonical.legacy_intent_digest = t.legacy_digest))
                   THEN canonical.removal_scope = 'store' OR canonical.project_id = $1
                 ELSE true END
             )
           ) AS scope_match,
           CASE WHEN t.result IS NOT NULL AND cardinality($2::text[]) > 0 THEN ARRAY(
             SELECT DISTINCT tok.val
             FROM jsonb_path_query(t.result, 'strict $.**') AS tree(token)
             CROSS JOIN LATERAL (
               SELECT key AS val FROM jsonb_object_keys(token) AS key
                WHERE jsonb_typeof(token) = 'object'
               UNION ALL
               SELECT token #>> '{}' WHERE jsonb_typeof(token) = 'string'
             ) tok
             -- Let a generic prepared plan hash the key set once instead
             -- of linearly searching the array for every JSON token.
             WHERE tok.val COLLATE "C" IN (SELECT unnest($2::text[]))
           ) ELSE ARRAY[]::text[] END AS matched_keys
    FROM terminal t
)
