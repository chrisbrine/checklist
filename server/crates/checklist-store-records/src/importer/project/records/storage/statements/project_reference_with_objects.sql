WITH wanted AS (
  SELECT w.* FROM jsonb_to_recordset($1) AS w(object uuid,project text,ticket text,revision bigint,
      key text,representation text,size bigint,sha256 text,id text,kind text,name text,family text)
    JOIN checklist.move_import_objects m ON m.object_key=w.key AND m.digest=decode(w.sha256,'hex')
      AND m.bytes=w.size AND m.verified
), imported AS (
  INSERT INTO checklist.objects (id,object_series_id,project_id,ticket_id,kind,revision,
    object_version,bucket,object_key,display_name,size,sha256,state,created_at,updated_at)
  SELECT object,object,project,ticket,kind,revision,1,$2,key,name,size,decode(sha256,'hex'),
    'available',$3,$3
  FROM wanted
  RETURNING id
) INSERT INTO checklist.object_references
    (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active,linked_at)
  SELECT imported.id,family,wanted.id,representation,project,ticket,true,$3
  FROM imported JOIN wanted ON wanted.object=imported.id
