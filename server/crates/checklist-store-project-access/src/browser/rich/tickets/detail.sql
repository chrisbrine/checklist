SELECT COALESCE(t.brief,''),COALESCE((SELECT jsonb_agg(jsonb_build_object(
   'id',COALESCE(item->>'id',n::text),'text',COALESCE(item->>'text',item->>'title',
        item->>'description',CASE WHEN jsonb_typeof(item)='string' THEN item #>> '{}' END,'')) ORDER BY n)
   FROM jsonb_array_elements(CASE WHEN jsonb_typeof(t.details->'acceptance')='array'
        THEN t.details->'acceptance' ELSE '[]'::jsonb END) WITH ORDINALITY a(item,n)),'[]'::jsonb),
   CASE WHEN m.id IS NOT NULL THEN jsonb_build_object('manifest_id',m.id,
     'sha256',encode(m.digest,'hex'),'acceptance_revision',m.acceptance_revision::text) END
 FROM checklist.tickets t LEFT JOIN checklist.manifests m ON (m.project_id,m.task_id,m.id)=(t.project_id,t.id,t.current_manifest_id)
 WHERE t.project_id=$1 AND t.id=$2
