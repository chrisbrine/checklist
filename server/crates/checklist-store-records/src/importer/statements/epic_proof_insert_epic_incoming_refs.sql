WITH named AS MATERIALIZED (
    SELECT DISTINCT e.id FROM checklist.epics e WHERE e.id::text=ANY($4::text[])
)
SELECT checklist.epic_ref_l3_add_values($1,$2,$3,ARRAY(SELECT n.id::text FROM named n))
