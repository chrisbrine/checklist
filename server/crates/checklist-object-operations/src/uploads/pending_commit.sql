SELECT o.intent->>'proof_digest',o.state='running',c.method='attachment_add',o.intent->>'description'
FROM checklist.commands c
JOIN checklist.operations o USING(principal,command_id)
JOIN checklist.internal_receipts a ON a.id='operation-authority:' || o.id::text
JOIN checklist.project_removal_fences f ON f.project_id=o.project_id
JOIN checklist.worker_jobs j ON j.kind='operation' AND j.target_id=o.id::text
    AND j.dedupe_key=j.target_id AND j.project_id=o.project_id
WHERE o.id=$1 AND c.command_id=$2 AND c.principal=$3
  AND (c.method='upload_commit' OR (c.method='attachment_add' AND $12='attachment_add'))
  AND o.method=c.method
  AND c.project_id=$4 AND o.project_id=c.project_id
  AND c.receipt_kind='command' AND c.state='accepted'
  AND o.state IN ('queued','running') AND o.incarnation=$5 AND c.incarnation=o.incarnation
  AND o.intent_digest=c.digest AND o.intent->>'upload_id'=$6
  AND o.intent ? 'proof_digest' AND j.state IN ('ready','suspended')
  AND o.grant_generation=$7 AND o.captured_removal_epoch=f.epoch AND o.removal_scope='project'
  AND a.family='operation_authority' AND a.subject_id=o.id::text AND a.project_id=o.project_id
  AND a.details->'removes_content'='false'::jsonb
  AND a.details->'identity'=jsonb_build_object('issuer',$8::text,'generation',$9::bigint,
      'authority_epoch',$10::bigint,'kind',$11::text)
FOR UPDATE OF c,o,j
