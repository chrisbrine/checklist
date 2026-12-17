UPDATE checklist.backup_generations g SET state='complete',revision=g.revision+1,
   completed_at=clock_timestamp(),verified_at=clock_timestamp(),manifest_object=$2,manifest_sha256=$3,
   applied_event_head=b.source_head,
   cleanup_proof_order=COALESCE(
       CASE WHEN jsonb_typeof(g.details->'staged_proof_order')='number'
            THEN (g.details->>'staged_proof_order')::bigint END,
       nextval('checklist.cleanup_backup_proof_order')
   ),
   object_count=$4,logical_bytes=$5,
   object_manifest_digest=COALESCE($6, g.object_manifest_digest),
   receipt_principal=o.principal,receipt_command_id=o.command_id,
   details=(g.details - 'staged_proof_order') || jsonb_strip_nulls(jsonb_build_object(
       'qualification_name',o.intent#>'{args,qualification_name}',
       'telemetry',$7::jsonb))
FROM checklist.operations o
JOIN checklist.installation i ON i.incarnation=o.incarnation
JOIN checklist.backup_capture_barriers b ON b.backup_id=$1::uuid::text AND b.state='capturing'
JOIN checklist.internal_receipts r ON r.id='operation-authority:' || $1::uuid::text
      AND r.family='operation_authority'
JOIN checklist.objects m ON m.id=$2 AND m.bucket_role='operator_recovery'
      AND m.state='available' AND m.sha256=$3
WHERE o.id=$1::uuid AND o.method='backup_create' AND o.state='running'
  AND g.id=$1::uuid::text AND g.state='capturing' AND b.source_snapshot_digest IS NOT NULL
RETURNING g.created_at,g.verified_at,o.project_id::text AS project,o.principal::text,o.command_id::text,
          o.intent,r.details#>>'{identity,issuer}' AS issuer,
          CASE r.details#>>'{identity,kind}' WHEN 'agent_session' THEN 'agent'
              WHEN 'owner_device' THEN 'human_ui' WHEN 'setup' THEN 'service' END AS origin,
          g.storage_format,g.cleanup_proof_order,g.parent_backup_id::text,
          g.end_lsn,g.base_backup_name
