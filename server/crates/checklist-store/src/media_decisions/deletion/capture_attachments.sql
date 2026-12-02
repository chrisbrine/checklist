WITH current_round AS MATERIALIZED (
    SELECT doc->>'predecessor_round_id' AS predecessor_id, doc->'done_task_cleanup' AS handoff
    FROM checklist.media_records
    CROSS JOIN LATERAL (SELECT COALESCE(checklist.retention_receipt_payload(payload_id),details::jsonb) AS doc) record
    WHERE project_id=$1 AND id=$2 AND family='media_round'
), candidate_docs AS MATERIALIZED (
    SELECT COALESCE(checklist.retention_receipt_payload(payload_id),details::jsonb)->'record_references' AS refs
    FROM checklist.media_records WHERE project_id=$1 AND id=ANY($3) AND family='media_candidate'
), candidates AS MATERIALIZED (
    SELECT ref->>'id' AS id
    FROM candidate_docs CROSS JOIN LATERAL jsonb_array_elements(
        CASE WHEN jsonb_typeof(refs)='array' THEN refs ELSE '[]'::jsonb END) ref
    WHERE ref->>'type'='attachment'
), selected AS MATERIALIZED (
    SELECT a.*, t.key AS task_key, s.category,
           CASE WHEN owner.id IS NOT NULL THEN owner.id::text END AS owner_id,
           CASE WHEN owner.id IS NOT NULL THEN owner.details->>'owner_kind' END AS owner_kind,
           CASE WHEN import.id IS NOT NULL THEN import.id::text END AS import_id,
           COALESCE(a.details->>'media_cleanup_round_id'=$2,false) AS marked,
           current_round.predecessor_id, current_round.handoff,
           CASE WHEN import.id IS NOT NULL AND a.task_id IS NULL THEN import.id::text END AS reciprocal,
           CASE WHEN import.id IS NOT NULL AND a.task_id IS NULL
                THEN sha256(convert_to(to_jsonb(import)::text,'UTF8')) END AS reciprocal_witness,
           CASE WHEN a.task_id IS NULL
                THEN sha256(convert_to(to_jsonb(a)::text,'UTF8'))
                ELSE sha256(convert_to(jsonb_build_array(to_jsonb(a),to_jsonb(t),to_jsonb(s))::text,'UTF8'))
           END AS attachment_witness,
           octet_length(to_jsonb(a)::text)::bigint AS bytes
    FROM checklist.attachments a CROSS JOIN current_round
    LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(a.project_id,a.task_id)
    LEFT JOIN checklist.statuses s ON (s.project_id,s.id)=(t.project_id,t.status_id)
    LEFT JOIN checklist.storage_jobs owner ON owner.project_id=a.project_id
       AND owner.id=a.details->>'attachment_owner_id' AND owner.id=ANY($4)
    LEFT JOIN checklist.storage_jobs import ON import.project_id=a.project_id
       AND import.id=a.details->>'storage_job_id' AND import.id=ANY($5)
       AND import.details->>'attachment_id'=a.id
    WHERE a.project_id=$1 AND (
        owner.id IS NOT NULL OR import.id IS NOT NULL OR a.id IN (SELECT id FROM candidates)
        OR a.id IN (SELECT j.details->>'attachment_id' FROM checklist.storage_jobs j
                    WHERE j.project_id=$1 AND j.id=ANY($5))
        OR a.details->>'media_cleanup_round_id'=$2)
), proofs AS MATERIALIZED (
    SELECT a.*, proof.witness AS proof_witness,
           COALESCE(a.marked AND a.predecessor_id IS NOT NULL AND a.owner_id IS NULL
                    AND a.import_id IS NULL AND proof.witness IS NULL,false) AS marker_unproved
    FROM selected a
    LEFT JOIN LATERAL (
        SELECT sha256(convert_to(jsonb_build_array(to_jsonb(predecessor),to_jsonb(intake),
                                    to_jsonb(owner),to_jsonb(import))::text,'UTF8')) AS witness
        FROM checklist.media_records predecessor
        LEFT JOIN checklist.storage_jobs import ON import.project_id=$1
            AND a.details->>'attachment_owner_id' IS NULL AND import.id=a.details->>'storage_job_id'
            AND import.kind='attachment_import' AND import.state IN ('committed','settled','repair_required')
            AND import.details->>'settled_reason' IS DISTINCT FROM 'canceled_media_staging'
            AND import.details->>'attachment_owner_kind'='media_intake'
            AND import.details->>'attachment_id'=a.id
        JOIN checklist.storage_jobs owner ON owner.project_id=$1
            AND owner.id=COALESCE(a.details->>'attachment_owner_id',import.details->>'attachment_owner_id')
            AND owner.kind='media_attachment_owner' AND owner.details->>'owner_kind'='media_intake'
        JOIN checklist.media_records intake ON intake.project_id=$1 AND intake.family='media_intake'
            AND intake.round_id=predecessor.id
            AND COALESCE(checklist.retention_receipt_payload(intake.payload_id),intake.details::jsonb)->>'attachment_owner_id'=owner.id
        WHERE a.marked AND a.mode='managed' AND a.handoff->>'state'='handed_off'
            AND a.handoff->>'task_id'=a.task_id AND jsonb_typeof(a.handoff->'attachment_ids')='array'
            AND a.handoff->'attachment_ids' ? a.id::text
            AND predecessor.project_id=$1 AND predecessor.id=a.predecessor_id
            AND predecessor.family='media_round'
            AND predecessor.state IS DISTINCT FROM 'tombstone'
        ORDER BY intake.id LIMIT 1
    ) proof ON true
)
SELECT id::text,task_id::text,task_key,category,bytes,owner_id,owner_kind,import_id,
       reciprocal,reciprocal_witness,marker_unproved,
       (NOT marked AND owner_id IS NULL AND import_id IS NULL
                    AND (details ? 'attachment_owner_id' OR details ? 'storage_job_id')) AS borrowed,
       CASE WHEN proof_witness IS NULL THEN attachment_witness
            ELSE sha256(attachment_witness || proof_witness) END AS witness
FROM proofs ORDER BY id LIMIT $6
