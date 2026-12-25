INSERT INTO checklist.projects(id,revision,name,key_prefix,archived,agent_rule_changes,policy_revision,
    taxonomy_revision,settings_revision,context_revision,closed_days,closed_purge_enabled,
    next_ticket_number,next_epic_number,next_triage_number)
VALUES ('held-project',1,'Held','HP',false,'allowed',1,1,1,1,3,true,1,1,1);
INSERT INTO checklist.project_work_fences(project_id) VALUES ('held-project') ON CONFLICT DO NOTHING;
INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES ('held-project','epic','EP-1',1,'Held');
INSERT INTO checklist.statuses(project_id,id,name,category,revision,sort_order)
VALUES ('held-project','done','Done','done',1,1);
INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,
    created_at,updated_at,closed_at,close_activity_at)
SELECT 'held-project','held-ticket','HP-1',1,'epic','done','Held','ready',at,at,at,at
FROM (SELECT clock_timestamp()-interval '10 days' AS at) aged;
INSERT INTO checklist.commands(principal,command_id,project_id,method,legacy_digest,state,result,
    semantic_committed)
SELECT 'fixture','receipt-'||lpad(n::text,6,'0'),'held-project','task_get','hash','succeeded',
       CASE WHEN n%1500=0 THEN '{"hold":true}'::jsonb ELSE '{}' END,true
FROM generate_series(1,60000) n;
ANALYZE checklist.commands;
CREATE OR REPLACE FUNCTION checklist.retention_references(doc jsonb, keys text[])
RETURNS boolean LANGUAGE plpgsql STRICT AS $$
BEGIN
    IF doc ? 'hold' THEN PERFORM pg_sleep(1); END IF;
    RETURN false;
END
$$;
