INSERT INTO checklist.projects(id,revision,name,key_prefix,archived,agent_rule_changes,policy_revision,
    taxonomy_revision,settings_revision,context_revision,closed_days,closed_purge_enabled,
    next_ticket_number,next_epic_number,next_triage_number)
VALUES ('held-project',1,'Held','HP',false,'allowed',1,1,1,1,3,true,1,1,1);
INSERT INTO checklist.project_work_fences(project_id) VALUES ('held-project') ON CONFLICT DO NOTHING;
INSERT INTO checklist.project_removal_fences(project_id) VALUES ('held-project') ON CONFLICT DO NOTHING;
INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
VALUES ('held-owner','held-owner-principal','owner_device',1,clock_timestamp());
INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
VALUES ('held-project','held-owner',1,'[]'::jsonb);
INSERT INTO checklist.media_records(id,project_id,revision,family,type_id,round_id,state,details,authored_at)
VALUES
    ('held-text','held-project',1,'media_review_type',NULL,NULL,'enabled',
     '{"enabled":true,"title":"Held","adopted_revision_id":"held-text-v1","draft_revision_id":"held-text-v1","adoptions":[{"type_revision_id":"held-text-v1"}],"created_at":"2026-12-25T00:00:00Z","record_references":[]}'::jsonb,
     clock_timestamp()),
    ('held-text-v1','held-project',1,'media_review_type_revision','held-text',NULL,NULL,
     '{"type_id":"held-text","schema":{"schema_version":1,"id":"held-text","name":"Held","fields":[],"slots":[{"id":"text","kind":"text","required":true}],"max_candidates":4,"layout":{"kind":"text_compare","review_in_draft":true}},"rubric":"","created_at":"2026-12-25T00:00:00Z","record_references":[]}'::jsonb,
     clock_timestamp()),
    ('held-round','held-project',1,'media_round','held-text',NULL,'draft',
     '{"title":"Held round","type_id":"held-text","type_revision_id":"held-text-v1","context_id":"held-context","state":"draft","attention_ids":[],"created_at":"2026-12-25T00:00:00Z","record_references":[]}'::jsonb,
     clock_timestamp()),
    ('held-context','held-project',1,'media_review_context','held-text','held-round',NULL,
     '{"kind":"snapshot","round_id":"held-round","type_id":"held-text","type_revision_id":"held-text-v1","source_ids":[],"signature":"0000000000000000000000000000000000000000000000000000000000000000","created_at":"2026-12-25T00:00:00Z","record_references":[]}'::jsonb,
     clock_timestamp());
INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES ('held-project','epic','EP-1',1,'Held');
INSERT INTO checklist.statuses(project_id,id,name,category,revision,sort_order)
VALUES ('held-project','open','Open','queued',1,1),('held-project','done','Done','done',1,2);
INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,
    created_at,updated_at,closed_at,close_activity_at)
SELECT 'held-project','held-ticket','HP-1',1,'epic','done','Held','ready',at,at,at,at
FROM (SELECT clock_timestamp()-interval '10 days' AS at) aged;
INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,
    created_at,updated_at)
VALUES ('held-project','other-ticket','HP-2',1,'epic','open','Other','ready',
    clock_timestamp(),clock_timestamp());
INSERT INTO checklist.cleanup_previews(project_id,id,preview_id,task_id,revision,task_revision,
    settings_revision,plan_fingerprint,created_at,historical,details)
SELECT 'held-project',
       'prev-' || lpad(n::text,6,'0') || CASE WHEN n%64=0 THEN '-hold' ELSE '' END,
       'tok-'||lpad(n::text,6,'0'),'other-ticket',1,1,1,'fp',clock_timestamp(),true,'{}'::jsonb
FROM generate_series(1,2560) n;
ANALYZE checklist.cleanup_previews;
CREATE OR REPLACE FUNCTION checklist.epic_reference_source_id(family text, kind text, doc jsonb)
RETURNS checklist.entity_id LANGUAGE plpgsql IMMUTABLE STRICT
SET search_path = checklist, pg_catalog AS $$
BEGIN
    IF family = 'cleanup_previews' AND (doc->>'id') LIKE '%-hold' THEN
        PERFORM pg_sleep(1);
    END IF;
    RETURN CASE
        WHEN family='epics' OR kind='event' THEN doc->>'id'
        ELSE 'source:' || encode(sha256(convert_to(
            jsonb_build_array(family,CASE family
                WHEN 'batch_members' THEN jsonb_build_array(doc->'batch_id',doc->'ordinal')
                WHEN 'ticket_tags' THEN jsonb_build_array(doc->'ticket_id',doc->'tag_id')
                WHEN 'object_references' THEN jsonb_build_array(doc->'object_id',doc->'ref_kind',doc->'ref_id',doc->'representation')
                WHEN 'conversation_participants' THEN jsonb_build_array(doc->'conversation_id',doc->'session_id')
                ELSE doc->'id' END)::text,'UTF8')),'hex')
    END;
END
$$;
CREATE TABLE checklist.held_lease_renewals (
    job_id uuid NOT NULL,
    old_until timestamptz NOT NULL,
    new_until timestamptz NOT NULL,
    lease_epoch bigint NOT NULL,
    attempt_count integer NOT NULL
);
CREATE FUNCTION checklist.record_held_lease_renewal() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO checklist.held_lease_renewals(job_id, old_until, new_until, lease_epoch, attempt_count)
    VALUES (NEW.id, OLD.lease_until, NEW.lease_until, NEW.lease_epoch, NEW.attempt_count);
    RETURN NEW;
END
$$;
CREATE TRIGGER record_held_lease_renewal
    AFTER UPDATE OF lease_until ON checklist.worker_jobs
    FOR EACH ROW
    WHEN (OLD.state = 'leased' AND NEW.state = 'leased' AND NEW.lease_until > OLD.lease_until)
    EXECUTE FUNCTION checklist.record_held_lease_renewal();
CREATE FUNCTION checklist.hold_active_operation() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    PERFORM pg_sleep(1.5);
    RETURN NEW;
END
$$;
CREATE TRIGGER hold_active_operation
    AFTER UPDATE OF state ON checklist.operations
    FOR EACH ROW
    WHEN (OLD.state = 'queued' AND NEW.state = 'running' AND NEW.method = 'media_intake_preview')
    EXECUTE FUNCTION checklist.hold_active_operation();
