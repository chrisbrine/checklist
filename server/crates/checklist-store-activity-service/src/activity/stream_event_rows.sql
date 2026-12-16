WITH page AS MATERIALIZED (
   SELECT e.seq,e.id,e.project_id,e.entity_id,e.entity_kind,e.entity_revision,e.kind,e.occurred_at,
          e.visibility,e.visibility_key
   FROM checklist.event_ids w
   CROSS JOIN LATERAL (
      SELECT e.seq,e.id,e.project_id,e.entity_id,e.entity_kind,e.entity_revision,e.kind,
             e.occurred_at,e.visibility,e.visibility_key
      FROM checklist.events e
      WHERE e.occurred_at=w.occurred_at AND e.seq=w.seq
      LIMIT 1
   ) e
   WHERE w.seq>$1 AND w.seq<=$2 ORDER BY w.seq LIMIT $3
)
SELECT p.seq, p.id::text, p.project_id::text, p.entity_id::text,
       CASE WHEN octet_length(p.entity_kind)<=128 THEN p.entity_kind END AS entity_kind,
       p.entity_revision::bigint,
       CASE WHEN octet_length(p.kind)<=128 THEN p.kind ELSE 'project_invalidated' END AS kind,
       to_jsonb(p.occurred_at) AS occurred_at,
       address.delivery,
       COALESCE(
       CASE WHEN p.project_id IS NULL THEN $5 AND p.visibility IN ('owner','installation')
            WHEN NOT (p.project_id::text=ANY($4::text[])) THEN false
            WHEN p.visibility='owner' THEN $5
            WHEN p.visibility='session' THEN $5 OR p.visibility_key=$6
            WHEN p.visibility='conversation' THEN $5 OR EXISTS (
               SELECT FROM checklist.conversation_participants c
               WHERE c.project_id=p.project_id AND c.conversation_id=p.visibility_key
                 AND c.session_id=$6 AND c.generation=$7)
            WHEN p.visibility='project' THEN $5 OR CASE
               WHEN p.entity_kind='conversation' THEN EXISTS (
                   SELECT FROM checklist.conversation_participants c
                   WHERE c.project_id=p.project_id AND c.conversation_id=p.entity_id
                     AND c.session_id=$6 AND c.generation=$7)
               WHEN p.entity_kind IN ('message','delivery') THEN EXISTS (
                   SELECT FROM checklist.messages m
                   WHERE m.project_id=p.project_id
                     AND m.id=CASE WHEN p.entity_kind='message' THEN p.entity_id
                         ELSE (SELECT d.message_id FROM checklist.deliveries d
                           WHERE d.project_id=p.project_id AND d.id=p.entity_id) END
                     AND (m.conversation_id IS NULL OR EXISTS (
                        SELECT FROM checklist.conversation_participants c
                        WHERE c.project_id=m.project_id AND c.conversation_id=m.conversation_id
                          AND c.session_id=$6 AND c.generation=$7)))
               ELSE true END
            ELSE false END,false) AS visible
FROM page p
LEFT JOIN LATERAL (
  SELECT jsonb_build_object(
    'project_id',d.project_id,'task_id',t.id,'message_id',d.message_id,'delivery_id',d.id,
    'recipient_authorization_generation',d.recipient_generation::text,
    'issue_state',CASE
      WHEN d.acknowledged_at IS NOT NULL OR d.state IN ('acknowledged','addressed')
        OR d.details ? 'owner_disconnect_ref' THEN 'clear'
      WHEN d.details->>'host_status'='held' THEN 'held_for_approval'
      WHEN d.details->>'host_status' IN ('refused','expired')
        OR d.external_outcome='definitively_refused'
        OR d.push_state='unavailable' THEN 'unavailable'
      WHEN d.external_outcome='unknown' OR d.push_state IN ('uncertain','delivery_uncertain') THEN 'uncertain'
      WHEN d.push_state='failed' THEN 'failed'
      ELSE 'clear' END
  ) AS delivery
  FROM checklist.deliveries d
  JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
  JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
    AND NOT t.purged AND NOT t.trashed
  WHERE $5 AND p.project_id::text=ANY($4::text[]) AND p.entity_kind='delivery'
    AND d.project_id=p.project_id AND d.id=p.entity_id
) address ON true
ORDER BY p.seq
