WITH projects AS MATERIALIZED (
    SELECT id, name, archived, revision FROM checklist.projects WHERE id::text=ANY($1)
), requests AS (
    SELECT 0 AS kind, h.project_id::text AS project, h.id::text AS id,
           jsonb_strip_nulls(jsonb_build_object(
               'kind', CASE WHEN r.id IS NOT NULL AND NOT h.owner_snoozed
                            AND h.state='pending' AND $2<>'legacy' THEN 'review' ELSE 'request' END,
               'id', CASE WHEN r.id IS NOT NULL AND NOT h.owner_snoozed
                            AND h.state='pending' AND $2<>'legacy' THEN r.id ELSE h.id END,
               'request_id', CASE WHEN r.id IS NOT NULL THEN h.id END,
               'project_id',h.project_id,'project_name',left(p.name,512),
               'task_id',t.id,'task_key',left(t.key,512),'title',left(COALESCE(NULLIF(h.form->>'title',''),
                   NULLIF(t.title,''),'Human Request'),512),
               'requester_display',left(h.requester_label,512),'blocking',h.blocking,
               'status', CASE WHEN h.state IN ('answered','resolved') THEN 'answered'
                              WHEN h.owner_snoozed THEN 'snoozed' ELSE 'open' END)) AS row,
           jsonb_build_array(p.revision,h.revision,r.revision,t.revision) AS revisions
    FROM checklist.human_requests h JOIN projects p ON p.id=h.project_id
    LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(h.project_id,h.task_id) AND NOT t.purged
    LEFT JOIN checklist.review_requests r ON (r.project_id,r.task_id,r.id,r.manifest_id)=
        (h.project_id,t.id,h.details->>'review_request_id',h.target_manifest_id)
        AND r.gate='human_approval' AND r.state='human_pending' AND r.details->>'human_request_id'=h.id
        AND t.current_manifest_id=r.manifest_id
    WHERE $2<>'media' AND (h.task_id IS NULL OR t.id IS NOT NULL)
      AND ((NOT p.archived AND h.state IN ('pending','open') AND NOT h.owner_snoozed
                AND (t.id IS NULL OR NOT t.trashed))
           OR ($2='snoozed' AND h.state IN ('pending','open') AND h.owner_snoozed)
           OR ($2='answered' AND h.state IN ('answered','resolved')))
), rounds AS MATERIALIZED (
    SELECT r.*, p.name AS project_name, p.revision AS project_revision
    FROM checklist.media_records r JOIN projects p ON p.id=r.project_id AND NOT p.archived
    WHERE $2='media' AND r.family='media_round' AND r.state IN ('draft','open')
), round_items AS NOT MATERIALIZED (
    SELECT i.*,r.project_name,r.project_revision,r.revision AS round_revision,
           r.state AS round_state,r.type_id AS round_type_id,
           r.details->>'type_revision_id' AS round_type_revision_id,
           t.id AS ticket_id,t.key AS ticket_key,t.revision AS ticket_revision
    FROM rounds r JOIN checklist.media_records i ON i.project_id=r.project_id
        AND i.round_id=r.id AND i.family='media_item'
        AND COALESCE(i.state,'') NOT IN ('deleted','deleting','tombstone')
    LEFT JOIN checklist.tickets t ON (t.project_id,t.id)=(i.project_id,COALESCE(i.task_id,r.task_id))
        AND NOT t.purged AND NOT t.trashed
    WHERE NOT EXISTS (
        SELECT FROM checklist.human_requests h
        WHERE h.project_id=i.project_id AND h.state IN ('pending','open')
          AND COALESCE(h.details->>'media_item_id',h.form->>'media_item_id')=i.id)
), drafts AS (
    SELECT 1 AS kind,i.project_id::text AS project,i.id::text AS id,
           jsonb_strip_nulls(jsonb_build_object(
               'kind','media','status','open','id',i.id,'project_id',i.project_id,
               'project_name',left(i.project_name,512),'title',
               left(COALESCE(NULLIF(target.details->>'title',''),NULLIF(i.details->>'title',''),'Media item'),512),
               'task_id',i.ticket_id,'task_key',left(i.ticket_key,512),'round_id',i.round_id,'round_state','draft',
               'target_id',target.id,'review_in_draft',true,'publication_ready',true)) AS row,
           jsonb_build_array(i.project_revision,i.round_revision,i.revision,target.revision,i.ticket_revision) AS revisions,
           (def.payload_id IS NOT NULL OR target.details->'publication_ready' IS NULL
            OR target.details->>'type_revision_id' IS DISTINCT FROM def.id) AS check_draft
    FROM round_items i
    JOIN checklist.media_records typ ON (typ.project_id,typ.id)=(i.project_id,i.round_type_id)
        AND typ.family='media_review_type' AND typ.details->>'adopted_revision_id' IS NOT NULL
    JOIN checklist.media_records def ON (def.project_id,def.id)=(i.project_id,i.round_type_revision_id)
        AND def.family='media_review_type_revision'
    JOIN checklist.media_records target ON (target.project_id,target.item_id,target.id)=
        (i.project_id,i.id,i.details->>'draft_target_id') AND target.family='media_item_target'
    WHERE i.round_state='draft'
      AND (def.details->'schema'->'layout'->'review_in_draft'='true' OR def.payload_id IS NOT NULL)
      AND (target.details->'publication_ready' IS DISTINCT FROM 'false'
           OR target.details->>'type_revision_id' IS DISTINCT FROM def.id)
), manifests AS MATERIALIZED (
    SELECT m.project_id,m.round_id,m.id,m.payload_id,m.details
    FROM rounds r JOIN checklist.media_records m ON m.project_id=r.project_id
        AND m.round_id=r.id AND m.id=r.details->>'manifest_id'
        AND m.family='media_round_manifest' AND r.state='open'
), detached AS MATERIALIZED (
    -- The existing reader verifies ordinals, length and SHA-256 before decoding.
    SELECT id,project_id,round_id,checklist.retention_receipt_payload(payload_id) AS body
    FROM manifests WHERE payload_id IS NOT NULL AND NOT (details ? 'page_count')
), members AS (
    SELECT m.project_id,m.round_id,entry.item_id,entry.target_id,entry.review_basis_signature
    FROM manifests m CROSS JOIN LATERAL
        jsonb_to_recordset(m.details->'items') AS entry(item_id text,target_id text,review_basis_signature text)
    UNION ALL
    SELECT m.project_id,m.round_id,entry.item_id,entry.target_id,entry.review_basis_signature
    FROM detached m CROSS JOIN LATERAL
        jsonb_to_recordset(CASE WHEN jsonb_typeof(m.body->'items')='array' THEN m.body->'items' END)
        AS entry(item_id text,target_id text,review_basis_signature text)
    UNION ALL
    SELECT m.project_id,m.round_id,entry.item_id,entry.target_id,entry.review_basis_signature
    FROM manifests m JOIN checklist.media_records page ON page.project_id=m.project_id
        AND page.round_id=m.round_id AND page.family='media_round_manifest_page'
        AND page.details->>'manifest_id'=m.id
    CROSS JOIN LATERAL jsonb_to_recordset(page.details->'items')
        AS entry(item_id text,target_id text,review_basis_signature text)
), published AS (
    SELECT 1 AS kind,i.project_id::text AS project,i.id::text AS id,
           jsonb_strip_nulls(jsonb_build_object(
               'kind','media','status','open','id',i.id,'project_id',i.project_id,
               'project_name',left(i.project_name,512),'title',
               left(COALESCE(NULLIF(target.details->>'title',''),NULLIF(i.details->>'title',''),'Media item'),512),
               'task_id',i.ticket_id,'task_key',left(i.ticket_key,512),'round_id',i.round_id,'round_state','open',
               'target_id',target.id)) AS row,
           jsonb_build_array(i.project_revision,i.round_revision,i.revision,target.revision,
                             i.ticket_revision,decision.revision) AS revisions
    FROM round_items i
    JOIN members member ON (member.project_id,member.round_id,member.item_id)=(i.project_id,i.round_id,i.id)
    JOIN checklist.media_records target ON (target.project_id,target.item_id,target.id)=
        (i.project_id,i.id,member.target_id) AND target.family='media_item_target'
    LEFT JOIN checklist.media_records decision ON (decision.project_id,decision.item_id,decision.id)=
        (i.project_id,i.id,i.details->>'last_decision_id') AND decision.family='media_owner_decision'
    WHERE i.round_state='open' AND
          (decision.id IS NULL OR decision.details->>'disposition'='withdrawn'
           OR decision.details->>'review_basis_signature' IS DISTINCT FROM member.review_basis_signature)
)
