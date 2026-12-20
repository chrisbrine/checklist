WITH named AS MATERIALIZED (
    SELECT DISTINCT e.id FROM checklist.epics e WHERE e.id::text=ANY($4::text[])
), indexed AS (
    INSERT INTO checklist.epic_incoming_refs (source_kind,source_id,source_project_id,target)
    SELECT $1,$2,$3,n.id FROM named n
    ON CONFLICT DO NOTHING
)
SELECT checklist.epic_ref_l3_add_values($1,$2,$3,ARRAY(SELECT n.id::text FROM named n))
