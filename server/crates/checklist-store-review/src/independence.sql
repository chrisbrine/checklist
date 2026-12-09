-- Review independence: does the reviewer match a recorded implementation identity?
-- Recorded identities: the manifest's contributors, its attempt and author fields,
-- and the caller's extra list ($5). A match is the same principal, the same session
-- or the same native conversation. One conversation spans its session generations and
-- re-enrollments and includes its subagents; only two different subagents of one
-- conversation count as separate (a fresh reviewer subagent). The native installation label
-- names the issuer app, which many conversations share, so it never matches alone.
-- Imported labels of the old service name one conversation as '<label>/<conversation>'.
WITH reviewer AS (
  SELECT s.native_conversation_id AS conversation,s.native_subagent_id AS subagent
  FROM checklist.sessions s WHERE s.id=$4 AND s.native_conversation_id IS NOT NULL
), recorded AS (
  SELECT c.principal::text AS principal,c.session_id::text AS session,c.snapshot->>'installation' AS label
  FROM checklist.manifest_contributors c WHERE c.project_id=$1 AND c.manifest_id=$2
  UNION ALL
  SELECT a.principal::text,a.session_id::text,a.details->>'installation'
  FROM checklist.manifests m JOIN checklist.attempts a
    ON a.project_id=m.project_id AND a.task_id=m.task_id AND a.id=m.attempt_id
  WHERE m.project_id=$1 AND m.id=$2
  UNION ALL
  SELECT m.details->>'author_principal',m.details->>'author_session_id',m.details->>'author_installation'
  FROM checklist.manifests m WHERE m.project_id=$1 AND m.id=$2
  UNION ALL
  SELECT x->>'principal',x->>'session_id',x->>'installation' FROM jsonb_array_elements($5::jsonb) x
)
SELECT EXISTS(SELECT 1 FROM recorded r
  LEFT JOIN checklist.sessions s ON s.id=r.session
  LEFT JOIN reviewer v ON true
  WHERE r.principal=$3 OR r.session=$4
    OR (s.native_conversation_id=v.conversation
        AND (s.native_subagent_id IS NULL OR v.subagent IS NULL OR s.native_subagent_id=v.subagent))
    OR right(r.label,length(v.conversation)+1)='/'||v.conversation)
