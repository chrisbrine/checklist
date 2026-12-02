SET LOCAL search_path TO checklist, pg_catalog;

CREATE INDEX review_attempts_exact_idx
    ON attempts(project_id,task_id,review_request_id)
    WHERE phase = 'review' AND state = 'active';

CREATE INDEX reviews_target_gate_idx ON reviews(project_id,task_id,manifest_id,gate,created_at,id);
CREATE UNIQUE INDEX batch_member_task_unique_idx ON batch_members(project_id,batch_id,task_id);
CREATE UNIQUE INDEX batch_lifecycle_record_unique_idx ON workflow_records(project_id,family,parent_id)
    WHERE family IN ('batch_claim','batch_disposition');
CREATE INDEX attempts_batch_idx ON attempts(project_id,(details->>'batch_id'),phase,state,task_id,id)
    WHERE details ? 'batch_id';
