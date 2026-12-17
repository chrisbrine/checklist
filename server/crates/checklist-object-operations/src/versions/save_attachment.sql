UPDATE checklist.attachments SET keep_original=$3,unlinked=$4,details=$5,revision=revision+1
WHERE project_id=$1 AND id=$2
RETURNING jsonb_strip_nulls(jsonb_build_object(
 'id',id,'project_id',project_id,'task_id',task_id,'artifact_id',artifact_id,
 'revision',revision,'name',name,'mode',mode,'availability',availability,
 'sha256',encode(sha256,'hex'),'size',size,'keep_original',keep_original,'unlinked',unlinked,
 'description',details->>'description','author',details->>'author','origin',details->>'origin',
 'hold_released_by',details->>'hold_released_by','hold_release_origin',details->>'hold_release_origin'))
