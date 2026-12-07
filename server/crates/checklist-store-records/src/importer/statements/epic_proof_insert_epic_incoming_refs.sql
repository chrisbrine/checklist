INSERT INTO checklist.epic_incoming_refs (source_kind,source_id,source_project_id,target)
SELECT DISTINCT $1,$2,$3,e.id FROM checklist.epics e WHERE e.id::text=ANY($4::text[])
ON CONFLICT DO NOTHING
