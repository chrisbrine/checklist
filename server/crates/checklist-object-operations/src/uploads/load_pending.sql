SELECT u.object_id,u.principal::text,o.object_series_id,o.object_version::bigint AS version,
       o.ticket_id::text AS ticket,u.ticket_revision::bigint AS ticket_revision,
       u.previous_object_id,u.commit_command_id,u.staging_key,o.bucket,o.object_key,
       o.size::bigint AS size,o.sha256::bytea AS sha256,u.expires_at,o.kind,o.display_name,
       u.expires_at <= clock_timestamp() AS expired,u.state
FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
WHERE u.id=$1 AND o.project_id=$2 AND u.issuer_id=$3 AND u.principal=$4
  AND u.issuer_generation<=$5 AND u.grant_generation=$6 AND u.authority_epoch=$7 AND u.incarnation=$8
  AND u.capability=$9 AND u.staging_version IS NULL AND o.provider_version IS NULL
  AND o.bucket_role='managed'
