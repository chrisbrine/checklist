UPDATE checklist.commands c SET state='expired',result=NULL,payload_id=NULL
FROM checklist.operations o
WHERE o.id=ANY($1::text[]::uuid[]) AND o.state IN ('queued','running')
  AND o.method='media_intake_preview'
  AND (c.principal,c.command_id)=(o.principal,o.command_id) AND c.state='accepted'
