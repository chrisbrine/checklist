use super::*;
pub(super) async fn candidates(
    db: &mut PgConnection,
    project: &str,
    scope: Scope<'_>,
    address: (&str, &str),
    recovery_imports: &[&str],
    limit: i64,
) -> Result<Vec<Candidate>, Fault> {
    let (principal, command) = address;
    let (members, job) = match scope {
        Scope::Prepared(rows) => (Some(sqlx::types::Json(rows)), None),
        Scope::Journal(job) => (None, Some(job)),
    };
    // Legacy events have only a raw identity. Typed events can distinguish
    // records that share that ID. Payload-only event matches use media kinds.
    let candidates = sqlx::query_as::<_, Candidate>(CANDIDATES)
        .bind(project)
        .bind(members)
        .bind(principal)
        .bind(command)
        .bind(recovery_imports)
        .bind(limit)
        .bind(job)
        .fetch_all(&mut *db)
        .await?;
    Ok(candidates)
}
const CANDIDATES: &str = "WITH members AS MATERIALIZED (
            SELECT (entry->>0) COLLATE \"C\" AS id, entry->>1 AS kind
            FROM jsonb_array_elements($2::jsonb) entry
            UNION ALL SELECT id,kind FROM checklist.media_deletion_journal_members
            WHERE job_id=$7 AND target
            UNION ALL SELECT entry->>0,entry->>1 FROM checklist.storage_job_items
            CROSS JOIN LATERAL jsonb_array_elements(descriptor->'members') entry
            WHERE job_id=$7 AND section='delete_members'
         ), tokens AS MATERIALIZED (
            SELECT ARRAY(SELECT id FROM members) AS ids
         ), recovery_commands AS MATERIALIZED (
            SELECT j.parent_principal AS principal,j.parent_command_id AS id
            FROM checklist.storage_jobs j
            WHERE j.project_id=$1 AND j.kind='attachment_import' AND j.id=ANY($5)
              AND j.state IN ('committed','repair_required') AND j.parent_command_id IS NOT NULL
         ), related_operations AS MATERIALIZED (
            SELECT o.* FROM checklist.operations o
            WHERE (o.project_id=$1 OR o.removal_scope='store')
              AND (o.principal,o.command_id)<>($3,$4)
              AND NOT EXISTS (SELECT FROM recovery_commands r WHERE (r.principal,r.id)=(o.principal,o.command_id))
              AND (checklist.retention_references(o.intent,(SELECT ids FROM tokens))
                OR checklist.retention_references(checklist.retention_receipt_payload(o.intent_payload_id),(SELECT ids FROM tokens)))
         )
         SELECT 'command' AS kind,c.command_id::text AS id,c.principal::text,
            COALESCE(own_op.state='succeeded'
              OR (error_op.state='failed' AND error_op.interruption_code IS NULL),false) AS terminal_operation,
            (c.protected_refcount>0 OR COALESCE(own_op.recoverable OR
               (own_op.state IN ('queued','running') AND own_op.method NOT IN ('media_intake_preview','media_round_delete')),false)
             OR COALESCE(error_op.recoverable OR
               (error_op.state IN ('queued','running') AND error_op.method NOT IN ('media_intake_preview','media_round_delete')),false)) AS protected,
            c.payload_id,sha256(convert_to(jsonb_build_array(to_jsonb(c),own_op.state,own_op.recoverable,
                error_op.state,error_op.recoverable,error_op.interruption_code)::text,'UTF8')) AS witness,
            (octet_length(c.principal)+octet_length(c.command_id)+
             COALESCE(p.bytes,octet_length(c.result::text),0))::bigint AS bytes
         FROM checklist.commands c LEFT JOIN checklist.payloads p ON p.id=c.payload_id
         LEFT JOIN checklist.operations own_op ON (own_op.principal,own_op.command_id)=(c.principal,c.command_id)
         LEFT JOIN checklist.operations error_op ON (error_op.principal,error_op.error_command_id)=(c.principal,c.command_id)
         WHERE (c.project_id=$1 OR c.project_id IS NULL OR own_op.removal_scope='store' OR error_op.removal_scope='store')
           AND c.state IN ('succeeded','failed') AND c.media_redaction_job_id IS NULL
           AND (c.principal,c.command_id)<>($3,$4)
           AND NOT EXISTS (SELECT FROM recovery_commands r WHERE (r.principal,r.id)=(c.principal,c.command_id)
               OR (r.principal,r.id)=(error_op.principal,error_op.command_id))
           AND (checklist.retention_references(c.result,(SELECT ids FROM tokens))
             OR checklist.retention_references(checklist.retention_receipt_payload(c.payload_id),(SELECT ids FROM tokens))
             OR EXISTS (SELECT FROM related_operations o WHERE o.principal=c.principal
                        AND (c.command_id=o.command_id OR c.command_id=o.error_command_id)))
         UNION ALL
         SELECT 'operation',o.id::text,NULL,false,
            o.recoverable OR (o.state IN ('queued','running') AND o.method NOT IN ('media_intake_preview','media_round_delete')),
            o.intent_payload_id,sha256(convert_to(to_jsonb(o)::text,'UTF8')),
            COALESCE(p.bytes,octet_length(o.intent::text),0)::bigint
         FROM related_operations o LEFT JOIN checklist.payloads p ON p.id=o.intent_payload_id
         WHERE o.state IN ('succeeded','failed') OR o.method NOT IN ('media_intake_preview','media_round_delete')
         UNION ALL
         SELECT 'event',e.id::text,NULL,false,false,NULL,
            sha256(convert_to(to_jsonb(e)::text,'UTF8')),octet_length(to_jsonb(e)::text)::bigint
         FROM checklist.events e WHERE e.project_id=$1
           AND ((e.entity_kind IS NULL AND e.entity_id IN (SELECT id FROM members))
                OR (e.entity_id,e.entity_kind) IN (SELECT id,kind FROM members)
                OR (starts_with(e.kind,'media_') AND e.kind<>'media_history_redacted'
                    AND checklist.retention_references(e.payload,(SELECT ids FROM tokens))))
         UNION ALL
         SELECT 'snapshot',s.id::text,NULL,false,false,s.payload_id,
            sha256(convert_to(to_jsonb(s)::text,'UTF8')),p.bytes::bigint
         FROM checklist.query_snapshots s JOIN checklist.payloads p ON p.id=s.payload_id
         WHERE checklist.retention_references(checklist.retention_receipt_payload(s.payload_id),(SELECT ids FROM tokens))
         ORDER BY kind,id,principal LIMIT $6";
