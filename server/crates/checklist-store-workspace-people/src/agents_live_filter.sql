r.is_current
AND s.state IN ('active', 'connected', 'current')
AND s.ended_at IS NULL
AND COALESCE(sp.status = 'active', false)
AND issuer.id IS NOT NULL
AND issuer.revoked_at IS NULL
AND issuer.generation = s.authorization_generation
