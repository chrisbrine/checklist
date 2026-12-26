SELECT v.row || jsonb_build_object('revision',v.revisions->>2,
   'form_revision',v.revisions->>3,'blocking',false,'created_at',COALESCE(item.authored_at,'epoch'::timestamptz)),
   COALESCE(item.authored_at,'epoch'::timestamptz),v.row->>'title'
 FROM (
    SELECT id,project,row,revisions FROM drafts WHERE NOT check_draft OR (project,id) IN (
       SELECT entry->>0,entry->>1 FROM jsonb_array_elements($7::jsonb) AS entry)
    UNION ALL SELECT id,project,row,revisions FROM published
 ) v JOIN checklist.media_records item ON item.project_id=v.project AND item.id=v.id
