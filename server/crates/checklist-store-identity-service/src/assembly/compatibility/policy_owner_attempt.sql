SELECT a.task_id::text AS task,a.phase,a.revision::bigint,a.details,a.token_verifier::bytea AS verifier
FROM checklist.attempts a
JOIN checklist.installation i ON i.singleton AND i.incarnation=a.authority_incarnation
  AND i.authority_epoch=a.authority_epoch
WHERE a.project_id=$1 AND a.id=$2 AND a.principal=$3 AND a.authority_incarnation=$4
  AND a.session_id IS NULL AND a.authorization_generation IS NULL AND a.parent_attempt_id IS NULL
  AND a.phase='implementation' AND a.state='active' AND a.token_verifier IS NOT NULL
FOR UPDATE OF a
