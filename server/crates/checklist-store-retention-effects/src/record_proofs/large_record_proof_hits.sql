-- The current-version proofs whose body may hold one of the target hashes $1, with the hashes
-- each one holds. The caller plans it with only the GIN path enabled: the table has few rows
-- and keeps its arrays out of line, so a sequential scan looks cheap to the planner but would
-- detoast and compare every array.
SELECT p.source_project_id::text,p.source_id::text,
       ARRAY(SELECT unnest($1::bigint[]) INTERSECT SELECT unnest(p.token_hashes)) AS hits
FROM checklist.retention_record_proofs p
WHERE p.token_hashes && $1::bigint[] AND p.extraction_version=$2
