-- The receipts among `candidates` that name one of the keys $2 or that carry a
-- large private body in the scope of project $1. The immutable linked
-- operation supplies the private error's original scope. Ambiguous or
-- missing historical bindings fall back to the store scope.
SELECT c.principal::text,c.command_id::text, c.protected_refcount>0 AS protected
FROM candidates c
LEFT JOIN checklist.operations slot ON (slot.principal,slot.error_command_id)=(c.principal,c.command_id)
LEFT JOIN checklist.operations canonical
  ON (canonical.principal,canonical.command_id)=(c.principal,c.command_id)
LEFT JOIN checklist.payloads payload ON payload.id=c.payload_id
WHERE (
    ((c.receipt_kind='operation_error' OR c.method='import_preview'
        OR ((canonical.id IS NOT NULL OR COALESCE(c.method,'') = ANY(ARRAY[
            'backup_create','restore_create','restore_preview','backup_prune_preview','backup_prune',
            'backup_incomplete_preview','backup_incomplete_retire','import_commit','import_rollback',
            'export_project','media_intake_preview','media_round_delete','task_purge','task_purge_preview'
        ])) AND COALESCE(payload.bytes,octet_length(c.result::text)) > 4194304))
     AND CASE
        WHEN slot.id IS NOT NULL THEN slot.removal_scope='store' OR slot.project_id=$1
        WHEN canonical.id IS NOT NULL AND c.receipt_kind='command'
             AND canonical.method=c.method
             AND canonical.project_id IS NOT DISTINCT FROM c.project_id
             AND ((canonical.intent_digest IS NOT NULL AND canonical.intent_digest=c.digest)
                OR (canonical.legacy_intent_digest IS NOT NULL
                    AND canonical.legacy_intent_digest=c.legacy_digest))
           THEN canonical.removal_scope='store' OR canonical.project_id=$1
        ELSE true END)
    OR checklist.retention_references(c.result,$2)
    OR (c.payload_id IS NOT NULL AND COALESCE(
           checklist.retention_references(checklist.retention_receipt_payload(c.payload_id),$2),true))
)
ORDER BY c.principal,c.command_id LIMIT $3
