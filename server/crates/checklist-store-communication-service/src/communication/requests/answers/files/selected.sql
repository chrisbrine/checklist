SELECT count(*) FROM (
  SELECT a.id FROM jsonb_to_recordset($1) AS selected(
       attachment_id text,revision bigint,sha256 text,file_request_id text,kind text)
  JOIN checklist.attachments a ON (a.project_id,a.task_id,a.id,a.revision)=
       ($2,$3,selected.attachment_id,selected.revision)
  JOIN checklist.owner_file_references r ON (r.project_id,r.attachment_id,r.revision)=
       (a.project_id,a.id,a.revision)
  JOIN checklist.owner_proofs capture ON capture.challenge_id=r.owner_proof_id
  JOIN checklist.owner_proofs answer ON answer.challenge_id=$7
       AND (capture.device_id,capture.device_generation)=(answer.device_id,answer.device_generation)
  WHERE (r.request_id,r.form_revision,r.file_request_id,r.workspace_revision,r.kind)=
        ($4,$5,selected.file_request_id,$6,selected.kind)
    AND (a.sha256,a.size)=(r.sha256,r.size) AND encode(r.sha256,'hex')=selected.sha256
    AND a.mode='external_reference' AND a.availability='available' AND NOT a.unlinked
  ORDER BY a.id FOR SHARE OF a,r
) matched
