WITH reserve AS (
    INSERT INTO checklist.event_ids (id,seq,occurred_at) VALUES ($1,$2,$3) RETURNING id
), scope AS (
    SELECT CASE
      WHEN NOT $8 OR $4::text IS NULL THEN 'owner'
      WHEN $5::text IS NULL THEN 'project'
      WHEN EXISTS (SELECT FROM checklist.conversations WHERE project_id=$4 AND id=$5)
        THEN 'conversation'
      WHEN $5=$4
        OR EXISTS (SELECT FROM checklist.tickets WHERE project_id=$4 AND id=$5)
        OR EXISTS (SELECT FROM checklist.triages WHERE project_id=$4 AND id=$5)
        OR EXISTS (SELECT FROM checklist.epics WHERE project_id=$4 AND id=$5)
        THEN 'project'
      ELSE 'owner' END AS visibility
)
INSERT INTO checklist.events
    (id,seq,occurred_at,project_id,entity_id,actor,kind,visibility,visibility_key,payload)
SELECT reserve.id,$2,$3,$4,$5,$6,$7,scope.visibility,
       CASE WHEN scope.visibility='conversation' THEN $5 END,$9 FROM reserve,scope
