SELECT jsonb_build_object('id',p.id,'selector','p1_' || encode(convert_to(p.id,'UTF8'),'hex'),
   'revision',p.revision::text,'name',p.name,'archived',p.archived,
   'brief',COALESCE(p.details->>'brief',''),
   'pinned_decisions',COALESCE((SELECT jsonb_agg(jsonb_build_object('id',pin->>'id','text',pin->>'body'))
     FROM jsonb_array_elements(CASE WHEN jsonb_typeof(p.details->'pinned_decisions')='array'
        THEN p.details->'pinned_decisions' ELSE '[]'::jsonb END) pin
     WHERE pin->>'id' IS NOT NULL AND pin->>'body' IS NOT NULL),'[]'::jsonb),
   'icon',(SELECT jsonb_build_object('object_id',o.id,'version',o.object_version::text,'sha256',encode(o.sha256,'hex'))
     FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
     WHERE r.project_id=p.id AND r.ref_kind='project' AND r.ref_id=p.id AND r.representation='icon' AND r.active
       AND o.project_id=p.id AND o.state='available' ORDER BY o.object_version DESC,o.id LIMIT 1),
   'default_view',jsonb_build_object(
     'group_by',COALESCE(nullif(btrim(p.details->'default_view'->>'group_by'),''),'status'),
     'order_by',COALESCE(nullif(btrim(p.details->'default_view'->>'order_by'),''),'manual')))
 FROM checklist.projects p WHERE p.id=$1
