-- Keep the exact artifact versions recorded by legacy review and owner
-- evidence. These history edges confer no current approval or file authority.
WITH manifest_evidence AS MATERIALIZED (
    SELECT project_id,id,task_id,
           coalesce(checklist.retention_receipt_payload(payload_id),details::jsonb)->'evidence' AS evidence
    FROM checklist.manifests
), references_to_resolve AS (
    SELECT m.project_id,m.task_id,'manifest' AS family,m.id AS source,
           artifact->>'artifact_id' AS attachment,artifact->>'sha256' AS digest
    FROM manifest_evidence m
    CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(m.evidence->'artifact_refs')='array'
        THEN m.evidence->'artifact_refs' ELSE '[]'::jsonb END) artifact
    UNION ALL
    SELECT m.project_id,m.task_id,'manifest',m.id,artifact->>'attachment_id',artifact->>'sha256'
    FROM manifest_evidence m
    CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(m.evidence->'acceptance_evidence')='array'
        THEN m.evidence->'acceptance_evidence' ELSE '[]'::jsonb END) accepted
    CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(accepted->'evidence_refs')='array'
        THEN accepted->'evidence_refs' ELSE '[]'::jsonb END) artifact
    WHERE artifact->>'kind' IN ('attachment','check_runner_report')
    UNION ALL
    SELECT project_id,task_id,'request',id,target_attachment_id,encode(target_digest,'hex')
    FROM checklist.human_requests WHERE target_attachment_id IS NOT NULL
    UNION ALL
    SELECT q.project_id,q.task_id,'request_response',r.id,artifact->>'artifact_id',artifact->>'sha256'
    FROM checklist.request_responses r JOIN checklist.human_requests q
      ON (q.project_id,q.id)=(r.project_id,r.request_id)
    CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(r.payload->'files')='array'
        THEN r.payload->'files' ELSE '[]'::jsonb END) file
    CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(file->'artifact_refs')='array'
        THEN file->'artifact_refs' ELSE '[]'::jsonb END) artifact
    WHERE file->>'mode'='managed'
    UNION ALL
    SELECT q.project_id,q.task_id,'request_response',r.id,image->>'artifact_id',image->>'sha256'
    FROM checklist.request_responses r JOIN checklist.human_requests q
      ON (q.project_id,q.id)=(r.project_id,r.request_id)
    CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(r.payload->'inspected_images')='array'
        THEN r.payload->'inspected_images' ELSE '[]'::jsonb END) image
)
INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active,linked_at)
SELECT DISTINCT o.id,e.family,e.source,'original',o.project_id,o.ticket_id,false,o.created_at
FROM references_to_resolve e JOIN checklist.object_references a
  ON a.project_id=e.project_id AND a.ticket_id=e.task_id AND a.ref_id=e.attachment
 AND a.ref_kind='attachment' AND a.representation='original' AND a.active
JOIN checklist.objects o ON o.id=a.object_id AND encode(o.sha256,'hex')=e.digest;
