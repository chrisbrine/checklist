-- Queued, unacknowledged receipts of earlier generations of one native
-- conversation, oldest first. The source filter supplies the live grant fence.
-- relay_skip_for is the newest receipt of the same note to the same session
-- that shows pickup, acknowledgment or a relay write with no host notice
-- (CL-398). A write on a closed generation counts only when it is more than
-- 30 seconds before the closure; missing timing permits replay (CL-403).
SELECT d.project_id::text AS project, d.id::text AS id, d.message_id::text AS message_id,
       d.recipient_generation::bigint AS source_generation, d.recipient_attempt_id::text AS attempt,
       d.details->>'label' AS label, d.details->>'triage_id' AS triage,
       CASE WHEN s.details->>'native_closure_old_generation'=d.recipient_generation::text
            THEN s.details->>'native_closure_ref' END AS closure_ref,
       (SELECT e.id::text FROM checklist.deliveries e
         WHERE e.project_id=d.project_id AND e.message_id=d.message_id
           AND e.recipient_session_id=d.recipient_session_id
           AND (e.acknowledged_at IS NOT NULL OR e.state IN ('acknowledged','addressed')
                OR (e.external_outcome='delivered' AND NOT (e.details ? 'native_sender_notice')
                    AND (e.recipient_generation::text IS DISTINCT FROM s.details->>'native_closure_old_generation'
                         OR e.updated_at < s.ended_at - interval '30 seconds')))
         ORDER BY e.storage_order DESC LIMIT 1) AS relay_skip_for
