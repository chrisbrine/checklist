WITH fenced AS (
  UPDATE checklist.issuer_bindings SET generation=$4
  WHERE id=$2 AND generation=$3 AND revoked_at IS NULL
  RETURNING id
), sessions AS (
  UPDATE checklist.sessions s
  SET authorization_generation=$4,state='fenced',revision=s.revision+1,
      details=(s.details-'owner_reconnect_allowed') || $5::jsonb
  FROM fenced f WHERE s.id=f.id AND s.authorization_generation=$3
  RETURNING s.id
), credentials AS (
  UPDATE checklist.identity_token_families f SET revoked_at=statement_timestamp()
  FROM sessions s WHERE f.issuer_id=s.id AND f.revoked_at IS NULL
  RETURNING f.id
)
UPDATE checklist.session_projects sp
SET status='owner_disconnected',generation=$4
FROM sessions s WHERE sp.project_id=$1 AND sp.session_id=s.id AND sp.generation=$3
