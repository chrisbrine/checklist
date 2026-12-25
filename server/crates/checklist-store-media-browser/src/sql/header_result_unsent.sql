-- Batched manifest members + current decisions + previously sent baseline decisions for result.unsent.
WITH sent_req AS MATERIALIZED (
    SELECT decision_id, task_id, ord
    FROM unnest($3::text[], $4::text[]) WITH ORDINALITY AS s(decision_id, task_id, ord)
), round_row AS MATERIALIZED (
    SELECT r.id, r.details
    FROM checklist.media_records r
    WHERE r.project_id = $1 AND r.id = $2 AND r.family = 'media_round'
), manifest_root AS MATERIALIZED (
    SELECT m.id, m.payload_id, m.details
    FROM round_row r
    JOIN checklist.media_records m
      ON (m.project_id, m.id, m.family) =
         ($1, r.details->>'manifest_id', 'media_round_manifest')
    WHERE m.round_id = r.id
