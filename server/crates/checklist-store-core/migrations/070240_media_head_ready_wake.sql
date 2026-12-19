-- CL-767: a queued media round deletion waits behind the earlier deletion of its project
-- (the claim gate in checklist-store-admission queues/claim.sql). Its own worker job does not
-- change when that head ends, so the routed wake of 070235 never fires for it. When the head
-- leaves queued or running anywhere (its worker, a cancellation, another worker or a repair)
-- and a deletion of the project still waits, wake the operation lanes on checklist_job_ready
-- so the follower is claimed at once instead of after the blocked backoff. The existing
-- assembly_media_head_complete trigger and its checklist_jobs notification are unchanged.
-- Additive and idempotent: a new function and trigger, replaced in place on a rerun.
CREATE OR REPLACE FUNCTION checklist.notify_media_deletion_follower() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    IF EXISTS (SELECT FROM checklist.operations o WHERE o.project_id = NEW.project_id
               AND o.method = 'media_round_delete' AND o.state IN ('queued', 'running')) THEN
        PERFORM pg_catalog.pg_notify('checklist_job_ready', 'operation');
    END IF;
    RETURN NULL;
END;
$$;
REVOKE ALL ON FUNCTION checklist.notify_media_deletion_follower() FROM PUBLIC;

CREATE OR REPLACE TRIGGER media_deletion_follower_ready AFTER UPDATE OF state
    ON checklist.operations FOR EACH ROW
    WHEN (OLD.method = 'media_round_delete' AND OLD.state IN ('queued', 'running')
        AND NEW.state NOT IN ('queued', 'running'))
    EXECUTE FUNCTION checklist.notify_media_deletion_follower();
