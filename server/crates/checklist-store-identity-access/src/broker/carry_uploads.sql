-- Carry un-expired reserved managed uploads across same-authority broker re-enrollment.
UPDATE checklist.uploads u
SET issuer_generation = $3, grant_generation = $6
FROM checklist.objects o, checklist.installation i
WHERE u.object_id = o.id AND o.project_id = $4
  AND u.issuer_id = $1 AND u.principal = $1
  AND u.state = 'reserved' AND u.expires_at > clock_timestamp()
  AND u.staging_version IS NULL AND o.provider_version IS NULL
  AND o.bucket_role = 'managed'
  AND u.issuer_generation = $2 AND u.grant_generation = $5
  AND u.authority_epoch = i.authority_epoch AND u.incarnation = i.incarnation
  AND i.singleton
