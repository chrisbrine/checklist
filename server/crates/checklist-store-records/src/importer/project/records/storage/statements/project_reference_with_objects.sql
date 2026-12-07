WITH imported AS (
  INSERT INTO checklist.objects (id,object_series_id,project_id,ticket_id,kind,revision,
    object_version,bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
  VALUES ($1,$1,$2,$3,$12,$4,1,$5,$6,$13,$8,$9,'available',$10,$10)
  RETURNING id
) INSERT INTO checklist.object_references
    (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active,linked_at)
  SELECT imported.id,$14,$11,$7,$2,$3,true,$10 FROM imported
