WITH saved AS (
  INSERT INTO checklist.storage_holds (id,project_id,object_id,attachment_id,revision,
      owner_reference_id,kind,state,expires_at,details)
  VALUES ($1,$2,$3,
      CASE WHEN $7='reader' AND NOT EXISTS (
          SELECT FROM checklist.attachments WHERE project_id=$2 AND id=$4
      ) THEN NULL ELSE $4 END,
      $5,$6,$7,$8,$9,$10) RETURNING object_id
) UPDATE checklist.objects o SET hold=true FROM saved
  WHERE o.id=saved.object_id AND $11
