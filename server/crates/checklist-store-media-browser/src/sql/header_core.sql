-- Round header core prefix up to manifest_root (joined with manifest_members_header.sql + header_core_tail.sql).
WITH round_row AS MATERIALIZED (
    SELECT r.id, r.project_id, r.revision, r.type_id, r.state, r.task_id, r.authored_at,
           r.details,
           COALESCE(checklist.retention_receipt_payload(r.payload_id), r.details::jsonb) AS body
    FROM checklist.media_records r
    WHERE r.project_id = $1 AND r.id = $2 AND r.family = 'media_round'
      AND r.state IN ('draft', 'open', 'closed', 'canceled', 'archived')
), def_row AS MATERIALIZED (
    SELECT d.id,
           COALESCE(checklist.retention_receipt_payload(d.payload_id), d.details::jsonb) AS body
    FROM round_row r
    JOIN checklist.media_records d
      ON (d.project_id, d.id, d.family) =
         (r.project_id, r.body->>'type_revision_id', 'media_review_type_revision')
), ctx_row AS MATERIALIZED (
    SELECT COALESCE(checklist.retention_receipt_payload(c.payload_id), c.details::jsonb) AS body
    FROM round_row r
    JOIN checklist.media_records c
      ON (c.project_id, c.id, c.family) =
         (r.project_id, r.body->>'context_id', 'media_review_context')
), typ_row AS MATERIALIZED (
    SELECT typ.details->>'adopted_revision_id' IS NOT NULL AS type_adopted,
           COALESCE(typ.state = 'retired', false) AS type_retired,
           left(COALESCE(typ.details->>'title', ''), 512) AS type_title
    FROM round_row r
    JOIN checklist.media_records typ
      ON (typ.project_id, typ.id, typ.family) = (r.project_id, r.type_id, 'media_review_type')
), pending_hr AS MATERIALIZED (
    SELECT DISTINCT COALESCE(h.details->>'media_item_id', h.form->>'media_item_id') AS item_id
    FROM checklist.human_requests h
    WHERE h.project_id = $1 AND h.state IN ('pending', 'open')
      AND COALESCE(h.details->>'media_item_id', h.form->>'media_item_id') IS NOT NULL
), round_items AS MATERIALIZED (
    SELECT i.id, i.details
    FROM round_row r
    JOIN checklist.media_records i
      ON i.project_id = r.project_id AND i.family = 'media_item' AND i.round_id = r.id
     AND COALESCE(i.state, '') NOT IN ('deleted', 'deleting', 'tombstone')
), manifest_root AS MATERIALIZED (
    SELECT m.id, m.payload_id, m.details
    FROM round_row r
    JOIN checklist.media_records m
      ON (m.project_id, m.id, m.family) =
         (r.project_id, r.body->>'manifest_id', 'media_round_manifest')
    WHERE r.state = 'open' AND m.round_id = r.id
