-- The page's trusted proofs that are still the proofs the page read (same extraction version,
-- payload ID, digest and part fingerprint), each with the stored hashes among the target hashes
-- $1, or an empty array when it holds none. Both come from this one statement, so from one
-- snapshot: a proof missing from the result changed or disappeared since the page read it and
-- is read exactly. The caller disables sequential and plain index scans, so the hash probe stays
-- a GIN bitmap scan and never detoasts the other token arrays.
WITH page AS MATERIALIZED (
    SELECT project_id COLLATE "C" AS project_id,source_id COLLATE "C" AS source_id,
           payload_id,payload_sha256,parts_fingerprint
    FROM unnest($3::text[],$4::text[],$5::uuid[],$6::bytea[],$7::bytea[])
         AS k(project_id,source_id,payload_id,payload_sha256,parts_fingerprint)
), confirmed AS MATERIALIZED (
    SELECT p.source_project_id,p.source_id
    FROM page k JOIN checklist.retention_record_proofs p
      ON (p.source_project_id,p.source_id)=(k.project_id,k.source_id)
    WHERE p.extraction_version=$2 AND p.payload_id=k.payload_id
      AND p.payload_sha256=k.payload_sha256 AND p.parts_fingerprint=k.parts_fingerprint
), hit AS MATERIALIZED (
    SELECT p.source_project_id,p.source_id,
           ARRAY(SELECT unnest($1::bigint[]) INTERSECT SELECT unnest(p.token_hashes)) AS hits
    FROM checklist.retention_record_proofs p
    WHERE p.token_hashes && $1::bigint[] AND p.extraction_version=$2
)
SELECT c.source_project_id::text,c.source_id::text,COALESCE(h.hits,'{}'::bigint[]) AS hits
FROM confirmed c LEFT JOIN hit h USING (source_project_id,source_id)
