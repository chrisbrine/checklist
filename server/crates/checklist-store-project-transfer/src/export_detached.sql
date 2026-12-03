WITH records(id, family, body, payload_id) AS (
    SELECT id, family, to_jsonb(r), payload_id
      FROM checklist.project_revisions r WHERE project_id=$1
    UNION ALL
    SELECT id, family, to_jsonb(r), payload_id FROM checklist.media_records r WHERE project_id=$1
    UNION ALL
    SELECT id, family, to_jsonb(r), payload_id FROM checklist.workflow_records r
      WHERE project_id=$1 AND family IN ('import_receipt','task_alias','task_session','checkpoint',
        'batch_claim','batch_disposition','finding_resolution','source_capture','source_execution','policy_proposal')
    UNION ALL
    SELECT r.id, 'profiles', to_jsonb(r), payload_id
      FROM checklist.internal_receipts r
      WHERE r.family='legacy_profile' AND (r.project_id IS NULL OR r.project_id=$1)
        AND EXISTS (SELECT 1 FROM checklist.sessions s JOIN checklist.session_projects p ON p.session_id=s.id
                    WHERE p.project_id=$1 AND s.details->>'profile_id'=r.id)
    UNION ALL
    SELECT m.id, 'manifest', to_jsonb(m)||jsonb_build_object('digest',encode(m.digest,'hex'),
          'contributors',COALESCE((SELECT jsonb_agg(c.snapshot||jsonb_strip_nulls(
             jsonb_build_object('principal',c.principal,'session_id',c.session_id)) ORDER BY c.ordinal)
           FROM checklist.manifest_contributors c
           WHERE (c.project_id,c.manifest_id)=(m.project_id,m.id)),'[]'::jsonb)), m.payload_id
      FROM checklist.manifests m WHERE m.project_id=$1
)
SELECT id::text,family,body-'payload_id',payload_id
  FROM records
  WHERE $2::text IS NULL OR (id,family)>($2,$3)
  ORDER BY id,family LIMIT 200
