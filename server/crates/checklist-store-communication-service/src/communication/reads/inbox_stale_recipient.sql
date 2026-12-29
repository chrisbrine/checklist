(d.recipient_generation=$3 AND d.state=ANY($12::text[]) AND (
m.id IS NOT NULL AND NOT COALESCE(t.purged,false)
AND NOT (d.details ?| array['native_closure_ref','owner_disconnect_ref','restore_incarnation','quarantined'])
AND (({DIRECT} AND NOT (d.details ? 'recipient_designation_id'))
     OR d.details->>'recipient_designation_id'=$5::uuid::text)
AND (NOT (d.details ? 'recipient_grant')
     OR d.details->'recipient_grant'->>'project_grant_generation'= CASE
          WHEN d.details ? 'recipient_designation_id' THEN $6::bigint::text
          ELSE (SELECT g.generation::text FROM checklist.project_grants g
                WHERE g.project_id=d.project_id AND g.issuer_id=$2 AND g.revoked_at IS NULL)
        END)
AND (m.conversation_id IS NULL OR EXISTS (
     SELECT 1 FROM checklist.conversation_participants cp WHERE cp.project_id=m.project_id
       AND cp.conversation_id=m.conversation_id AND cp.session_id=$2 AND cp.generation=$3))
))
OR (d.recipient_generation<$3 AND d.state IN ('queued','fenced','acknowledged','addressed') AND (
m.id IS NOT NULL AND NOT COALESCE(t.purged,false)
AND NOT (d.details ?| array['owner_disconnect_ref','restore_incarnation','quarantined'])
AND (({DIRECT} AND NOT (d.details ? 'recipient_designation_id'))
     OR d.details->>'recipient_designation_id'=$5::uuid::text)
AND (m.conversation_id IS NULL OR EXISTS (
     SELECT 1 FROM checklist.conversation_participants cp WHERE cp.project_id=m.project_id
       AND cp.conversation_id=m.conversation_id AND cp.session_id=$2 AND cp.generation=$3))
))
