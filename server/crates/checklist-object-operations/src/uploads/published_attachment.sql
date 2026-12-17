UPDATE checklist.attachments SET details=details||
    jsonb_build_object('description',COALESCE($3::text,''))
WHERE project_id=$1 AND id=$2 AND mode='managed' AND availability='available'
RETURNING jsonb_build_object(
    'id',id,'project_id',project_id,'task_id',task_id,'artifact_id',artifact_id,
    'name',name,'description',details->>'description','mode',mode,'availability',availability,
    'size',size,'sha256',encode(sha256,'hex'),'revision',revision,'keep_original',keep_original,
    'unlinked',unlinked,'author',details->>'author','origin',details->>'origin',
    'created_at',created_at,'object_version',$4::bigint,'object_id',$5::uuid)
