SELECT legacy_digest AS digest,state,semantic_committed AS committed,project_id::text AS scope,
       method,incarnation,
       CASE WHEN payload_id IS NULL THEN result::text
            ELSE COALESCE((SELECT convert_from(string_agg(p.data,''::bytea ORDER BY p.ordinal),'UTF8')
                           FROM checklist.payload_parts p WHERE p.payload_id=c.payload_id),'')
       END AS result_json
FROM checklist.commands c WHERE principal=$1 AND command_id=$2
