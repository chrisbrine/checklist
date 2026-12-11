UPDATE checklist.attachments SET availability='original_missing',revision=revision+1,
details=(details-'availability_error')||jsonb_build_object('original_loss',$4::jsonb)
WHERE project_id=$1 AND id=$2 AND revision=$3 AND mode='managed'
