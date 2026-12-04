"""Check the owner Received index against the verified message and delivery rows."""

import hashlib
from itertools import zip_longest

from evidence import canonical, exact, require


# Imported deliveries are quarantined. Compare all rows, including invisible
# rows used for later visibility transitions, and both kinds of receipt.
RECEIVED_ROWS = """
WITH messages AS (
    SELECT m.*, NOT COALESCE(t.trashed OR t.purged, false) AS visible,
           COALESCE(m.task_id, '') AS sort_task,
           -(extract(epoch FROM m.created_at)*1000000)::bigint AS sort_time
    FROM checklist.messages m
    LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(m.project_id,m.task_id)
    WHERE m.details->'canonical_record_invalid' IS DISTINCT FROM 'true'::jsonb
), expected AS (
    SELECT m.project_id, d.recipient_session_id AS recipient, 'd:'||d.id AS sort_id,
           m.id AS message_id, m.sort_task, m.sort_time, m.visible,
           jsonb_build_object(
               'recipient_session_id',d.recipient_session_id,
               'recipient_generation',CASE WHEN d.details ? 'recipient_authorization_generation'
                                           THEN d.recipient_generation::text END,
               'delivery_id',d.id,'routing_id',NULL,'state','quarantined',
               'transport_outcome',d.external_outcome,'recorded_at',d.created_at,
               'updated_at',d.updated_at,'acknowledged_at',d.acknowledged_at
           ) AS receipt
    FROM messages m JOIN checklist.deliveries d ON (d.project_id,d.message_id)=(m.project_id,m.id)
    WHERE d.details->'canonical_record_invalid' IS DISTINCT FROM 'true'::jsonb
    UNION ALL
    SELECT m.project_id, o.item->>'recipient_session_id', 'r:'||m.id||':'||o.position,
           m.id, m.sort_task, m.sort_time, m.visible,
           jsonb_build_object(
               'recipient_session_id',o.item->>'recipient_session_id',
               'recipient_generation',substring(o.item->>'binding_authorization_generation' FROM '^[1-9][0-9]{0,18}$'),
               'delivery_id',NULL,'routing_id','r:'||m.id||':'||o.position,
               'state','not_delivered_binding_stale','transport_outcome',NULL,
               'recorded_at',m.created_at,'updated_at',NULL,'acknowledged_at',NULL
           )
    FROM messages m CROSS JOIN LATERAL jsonb_array_elements(
        CASE jsonb_typeof(m.details->'delivery_omissions')
            WHEN 'array' THEN m.details->'delivery_omissions' ELSE '[]'::jsonb END
    ) WITH ORDINALITY AS o(item,position)
    WHERE jsonb_typeof(o.item->'recipient_session_id')='string'
      AND o.item->>'state'='not_delivered_binding_stale'
      AND (NOT o.item ? 'project_id' OR to_jsonb(m.project_id)=o.item->'project_id')
      AND (NOT o.item ? 'message_id' OR to_jsonb(m.id)=o.item->'message_id')
), compared AS (
    SELECT r.project_id,r.sort_id,0 AS side,to_jsonb(r) AS row FROM checklist.agents_received_rows r
    UNION ALL
    SELECT e.project_id,e.sort_id,1 AS side,to_jsonb(e) AS row FROM expected e
)
SELECT jsonb_build_array(side,row) FROM compared ORDER BY project_id COLLATE "C",sort_id COLLATE "C",side
"""


def verify_received(db):
    return verify_paired(db, RECEIVED_ROWS, "Agents Received row or receipt parity differs")


def verify_paired(db, sql, discrepancy):
    digest = hashlib.sha256()
    count = 0
    rows = db.rows(sql)
    for actual, expected in zip_longest(rows, rows):
        require(actual is not None and expected is not None and exact(actual[0], 0) and exact(expected[0], 1)
                and exact(actual[1], expected[1]), discrepancy)
        digest.update(canonical(actual[1]) + b"\n")
        count += 1
    return {"rows": count, "sha256": digest.hexdigest()}
