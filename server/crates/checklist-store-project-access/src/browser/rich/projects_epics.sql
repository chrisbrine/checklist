SELECT jsonb_build_object('id',e.id,'project_id',e.project_id,'key',e.key,'title',e.name,
    'summary',COALESCE(e.details->>'summary',e.details->>'brief',''),'revision',e.revision::text,
    'archived',e.archived,'status',COALESCE(e.details->>'status',CASE WHEN e.archived THEN 'archived' ELSE 'active' END),
    'ticket_count',(SELECT count(*)::text FROM checklist.tickets t
     WHERE t.project_id=e.project_id AND t.epic_id=e.id AND NOT t.trashed AND NOT t.purged))
 FROM checklist.epics e WHERE e.project_id=$1 ORDER BY e.storage_order LIMIT $2 OFFSET $3
