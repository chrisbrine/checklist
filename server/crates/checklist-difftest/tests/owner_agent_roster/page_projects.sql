WITH fixture_projects AS (
    INSERT INTO checklist.projects (id,revision,name,key_prefix,agent_rule_changes,policy_revision,taxonomy_revision,
        settings_revision,context_revision,closed_days,next_ticket_number,next_epic_number,next_triage_number)
    SELECT CASE WHEN $1 THEN 'bulk-' ELSE 'page-' END||lpad(n::text,2,'0'),1,
        CASE WHEN $1 THEN '000 Bulk ' ELSE 'Numbered Project ' END||lpad(n::text,2,'0'),
        'P','owner_only',1,1,1,1,30,1,1,1
    FROM generate_series(1,CASE WHEN $1 THEN 3 ELSE 51 END) n
    RETURNING id
), owner_coverage AS (
    INSERT INTO checklist.project_grants (project_id,issuer_id,generation,capabilities)
    SELECT id,$2,1,'[]' FROM fixture_projects
), project_links AS (
    INSERT INTO checklist.session_projects (project_id,session_id,generation,status,inbox_ordinal)
    SELECT id,'roster-unknown',1,'active',100+row_number() OVER (ORDER BY id)
    FROM fixture_projects WHERE NOT $1
)
INSERT INTO checklist.project_grants (project_id,issuer_id,generation,capabilities)
SELECT id,'roster-unknown',1,'[]' FROM fixture_projects WHERE NOT $1;
