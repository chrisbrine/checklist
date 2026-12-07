INSERT INTO checklist.object_references
  (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active,linked_at)
SELECT id,$2,$3,'original',project_id,ticket_id,$4,created_at FROM checklist.objects
WHERE id=ANY($1) AND project_id=$5
