INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
VALUES($1,$2,$3,'original',$4,$5,true)
ON CONFLICT(object_id,ref_kind,ref_id,representation) DO NOTHING
