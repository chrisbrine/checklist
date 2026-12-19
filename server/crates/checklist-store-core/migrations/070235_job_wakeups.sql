-- CL-714: wake job workers only for their own queues. Every committed write that leaves a
-- worker job ready sends checklist_job_ready with the job kind as its payload, so a worker
-- process wakes only for the kinds it runs and no longer polls every lane on a timer.
-- PostgreSQL folds repeated kinds of one transaction into one notification, and a
-- notification is sent only when the transaction commits. Future availability and lease
-- expiry need no notification: a worker reads when the open jobs of its lanes next become
-- due and sleeps until then. A lost notification costs only latency; the durable rows stay
-- the only authority. The existing checklist_jobs and checklist_changes wakes are unchanged.
-- Additive and idempotent: no table is rewritten, and a rerun replaces the same objects.
CREATE OR REPLACE FUNCTION checklist.notify_worker_job_ready() RETURNS trigger
    LANGUAGE plpgsql SET search_path = pg_catalog AS $$
BEGIN
    PERFORM pg_catalog.pg_notify('checklist_job_ready', NEW.kind);
    RETURN NULL;
END;
$$;
REVOKE ALL ON FUNCTION checklist.notify_worker_job_ready() FROM PUBLIC;

CREATE OR REPLACE TRIGGER worker_job_ready AFTER INSERT OR UPDATE OF state, available_at
    ON checklist.worker_jobs FOR EACH ROW
    WHEN (NEW.state = 'ready') EXECUTE FUNCTION checklist.notify_worker_job_ready();
