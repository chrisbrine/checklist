WITH committed AS (
    SELECT COALESCE(max(bg.cleanup_proof_order), 0) AS floor_order
    FROM checklist.backup_generations bg
),
staged AS (
    SELECT
        (SELECT s.first_proof_order FROM checklist.backup_sealed_objects s
         CROSS JOIN committed c
         WHERE s.first_proof_order > c.floor_order
         ORDER BY s.first_proof_order ASC LIMIT 1) AS min_ord,
        (SELECT s.first_proof_order FROM checklist.backup_sealed_objects s
         CROSS JOIN committed c
         WHERE s.first_proof_order > c.floor_order
         ORDER BY s.first_proof_order DESC LIMIT 1) AS max_ord,
        EXISTS (
            SELECT 1 FROM checklist.backup_sealed_objects s
            CROSS JOIN committed c
            JOIN checklist.backup_generation_deltas d
              ON d.backup_id = $1::uuid::text
             AND d.change = 'added'
             AND d.object_id = s.object_id
             AND d.sha256 = s.sha256
            WHERE s.first_proof_order > c.floor_order
        ) AS owned_by_gen
)
UPDATE checklist.backup_generations g SET state='complete',revision=g.revision+1,
   completed_at=clock_timestamp(),verified_at=clock_timestamp(),manifest_object=$2,manifest_sha256=$3,
   applied_event_head=b.source_head,
   cleanup_proof_order=CASE
       WHEN staged.min_ord IS NOT NULL AND staged.min_ord = staged.max_ord THEN staged.min_ord
       ELSE nextval('checklist.cleanup_backup_proof_order')
   END,
   object_count=$4,logical_bytes=$5,
   object_manifest_digest=COALESCE($6, g.object_manifest_digest),
   receipt_principal=o.principal,receipt_command_id=o.command_id,
   details=g.details || jsonb_strip_nulls(jsonb_build_object(
       'qualification_name',o.intent#>'{args,qualification_name}',
       'telemetry',$7::jsonb))
FROM staged, checklist.operations o
JOIN checklist.installation i ON i.incarnation=o.incarnation
JOIN checklist.backup_capture_barriers b ON b.backup_id=$1::uuid::text AND b.state='capturing'
JOIN checklist.internal_receipts r ON r.id='operation-authority:' || $1::uuid::text
      AND r.family='operation_authority'
JOIN checklist.objects m ON m.id=$2 AND m.bucket_role='operator_recovery'
      AND m.state='available' AND m.sha256=$3
WHERE o.id=$1::uuid AND o.method='backup_create' AND o.state='running'
  AND g.id=$1::uuid::text AND g.state='capturing' AND b.source_snapshot_digest IS NOT NULL
  AND (staged.min_ord IS NULL OR (staged.min_ord = staged.max_ord AND staged.owned_by_gen))
RETURNING g.created_at,g.verified_at,o.project_id::text AS project,o.principal::text,o.command_id::text,
          o.intent,r.details#>>'{identity,issuer}' AS issuer,
          CASE r.details#>>'{identity,kind}' WHEN 'agent_session' THEN 'agent'
              WHEN 'owner_device' THEN 'human_ui' WHEN 'setup' THEN 'service' END AS origin,
          g.storage_format,g.cleanup_proof_order,g.parent_backup_id::text,
          g.end_lsn,g.base_backup_name
