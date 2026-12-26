EXISTS (
  SELECT FROM checklist.human_requests r CROSS JOIN (SELECT false AS owner) scope
  WHERE r.project_id=e.project_id
    AND r.task_id=CASE e.entity_kind
      WHEN 'attachment' THEN (SELECT task_id FROM checklist.attachments WHERE (project_id,id)=(e.project_id,e.entity_id))
      WHEN 'object' THEN (SELECT ticket_id FROM checklist.objects WHERE project_id=e.project_id
        AND id=CASE WHEN pg_input_is_valid(e.entity_id,'uuid') THEN e.entity_id::uuid END)
      WHEN 'review' THEN (SELECT task_id FROM checklist.reviews WHERE (project_id,id)=(e.project_id,e.entity_id))
      WHEN 'review_request' THEN (SELECT task_id FROM checklist.review_requests WHERE (project_id,id)=(e.project_id,e.entity_id))
      WHEN 'finding' THEN (SELECT task_id FROM checklist.findings WHERE (project_id,id)=(e.project_id,e.entity_id))
      WHEN 'manifest' THEN (SELECT task_id FROM checklist.manifests WHERE (project_id,id)=(e.project_id,e.entity_id))
      WHEN 'message' THEN (SELECT task_id FROM checklist.messages WHERE (project_id,id)=(e.project_id,e.entity_id))
      WHEN 'delivery' THEN (SELECT m.task_id FROM checklist.deliveries d JOIN checklist.messages m
         ON (m.project_id,m.id)=(d.project_id,d.message_id) WHERE (d.project_id,d.id)=(e.project_id,e.entity_id))
    END
    AND CASE
      WHEN e.entity_kind IN ('review','review_request','finding','manifest') THEN
        COALESCE(r.details->>'review_request_id',r.form->>'review_request_id') IS NOT NULL
      WHEN e.entity_kind IN ('delivery','message') THEN EXISTS (
        SELECT FROM checklist.request_responses a JOIN checklist.messages m
          ON m.project_id=a.project_id AND m.details->>'human_response_id'=a.id
            AND m.details->>'human_request_id'=a.request_id
        WHERE (a.project_id,a.request_id)=(r.project_id,r.id) AND m.task_id=r.task_id AND
