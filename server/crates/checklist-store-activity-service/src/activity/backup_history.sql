SELECT e.seq,jsonb_build_object(
        'id',e.id,'actor',e.actor,'kind',e.kind,'occurred_at',e.occurred_at,'data',
        jsonb_strip_nulls(jsonb_build_object(
           'origin',e.payload->'origin','session_id',e.payload->'session_id',
           'command_id',COALESCE(e.payload->'command_id',to_jsonb(o.command_id),g.details->'command_id'),
           'operation_id',e.payload->'operation_id','manifest_sha256',e.payload->'manifest_sha256',
           'qualification_name',COALESCE(e.payload->'qualification_name',g.details->'qualification_name'),
           'reason',e.payload->'reason','captured_at',COALESCE(e.payload->'captured_at',g.details->'captured_at'),
           'verified_at',COALESCE(e.payload->'verified_at',to_jsonb(g.verified_at)))))::text,
        NULL::text,NULL::text
    FROM (
       SELECT * FROM checklist.events
       WHERE kind='backup_created' AND seq>$3 AND $2::text=$1::text AND $5::text='backup'
         AND ((project_id=$1 AND (visibility='project' OR $6 AND visibility='owner'
               OR visibility='session' AND visibility_key=$7 AND $8::bigint>0))
            OR (project_id IS NULL AND payload->>'origin' IN ('human_ui','service')
                AND jsonb_typeof(payload->'project_ids')='array' AND (payload->'project_ids') ? $1))
       ORDER BY seq LIMIT $4
    ) e LEFT JOIN checklist.backup_generations g ON g.id=e.payload->>'operation_id'
    LEFT JOIN checklist.operations o ON o.id=CASE
        WHEN e.payload->>'operation_id' ~ '^[a-fA-F0-9]{8}(-[a-fA-F0-9]{4}){3}-[a-fA-F0-9]{12}$'
        THEN (e.payload->>'operation_id')::uuid END
      AND o.method='backup_create' AND o.principal=e.actor AND (o.project_id IS NULL OR o.project_id=$1)
    ORDER BY e.seq
