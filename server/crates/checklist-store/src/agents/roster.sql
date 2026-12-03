WITH covered AS (
    SELECT unnest($1::text[]) COLLATE "C" AS id
    UNION ALL SELECT '' WHERE $2::text IS NULL AND $3::text IS NULL
), computers AS (
    SELECT c.machine_id AS id,max(c.label) AS label,max(c.contact) AS contact
    FROM covered p
    CROSS JOIN LATERAL (
        SELECT machine_id,label,contact FROM checklist.agents_roster_computers
        WHERE project_id=p.id AND machine_id>$5 COLLATE "C" AND $3::text IS NULL
        ORDER BY machine_id LIMIT $6
    ) c
    GROUP BY c.machine_id ORDER BY c.machine_id LIMIT $6
), sessions AS (
    SELECT DISTINCT ON (s.session_id) s.session_id AS id,s.item
    FROM covered p
    CROSS JOIN LATERAL (
        (SELECT session_id,item FROM checklist.agents_roster_sessions
         WHERE project_id=p.id AND machine_id=$3 COLLATE "C" AND session_id>$5 COLLATE "C" AND $4
         ORDER BY session_id LIMIT $6)
        UNION ALL
        (SELECT session_id,item FROM checklist.agents_roster_sessions
         WHERE project_id=p.id AND machine_id=$3 COLLATE "C" AND session_id>$5 COLLATE "C"
           AND is_current AND NOT $4
         ORDER BY session_id LIMIT $6)
    ) s
    ORDER BY s.session_id LIMIT $6
)
SELECT id,item FROM sessions
UNION ALL
SELECT id,jsonb_build_object('machine_id',id,'label',label,'last_verified_contact_at',contact)
FROM computers
ORDER BY id
