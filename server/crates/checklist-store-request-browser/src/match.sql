  JOIN checklist.projects p ON p.id=r.project_id
  CROSS JOIN LATERAL (SELECT $6::bool AS owner,true AS more,
    r.project_id=ANY($7::text[]) AS tickets,r.project_id=ANY($8::text[]) AS agents,
    r.project_id=ANY($9::text[]) AS notes) scope
  WHERE r.project_id=ANY($1::text[])
    AND (NOT p.archived OR r.owner_snoozed OR r.state IN ('answered','resolved'))
    AND r.state IN ('pending','open','answered','resolved') AND
