SET LOCAL search_path TO checklist, pg_catalog;

-- NULL is retained history or authority requiring explicit reconciliation.
ALTER TABLE attempts ADD COLUMN authority_incarnation uuid;
ALTER TABLE attempts ADD COLUMN authority_epoch revision_number;
CREATE INDEX attempts_active_children_idx ON attempts(project_id,task_id,parent_attempt_id)
    WHERE state = 'active' AND parent_attempt_id IS NOT NULL;

-- Prefix candidates are a derived index. Root, ancestors and complete paths
-- share the same byte encoding. The final comparison always uses the path.
CREATE FUNCTION authority_path_prefixes(canonical_path text)
RETURNS SETOF bytea
LANGUAGE sql IMMUTABLE STRICT PARALLEL SAFE
SET search_path TO pg_catalog
AS $$
    WITH components(parts) AS (SELECT string_to_array(substr(canonical_path,2),'/'))
    SELECT sha256(convert_to('/','UTF8'))
    UNION ALL
    SELECT sha256(convert_to('/' || array_to_string(parts[1:n],'/'),'UTF8'))
      FROM components CROSS JOIN LATERAL generate_series(1,cardinality(parts)) n
$$;

-- Earlier components wrote no live authority. Preserve any active live scopes
-- present in an upgraded fixture or import rehearsal and validate them as usual.
INSERT INTO reservation_path_prefixes(storage_id,prefix_digest,project_id,attempt_id,ordinal)
SELECT r.storage_id,p.prefix_digest,r.project_id,r.attempt_id,r.ordinal
  FROM reservations r JOIN attempts a ON a.project_id=r.project_id AND a.id=r.attempt_id
  CROSS JOIN LATERAL authority_path_prefixes(r.canonical_path) p(prefix_digest)
 WHERE r.scope_kind='file' AND r.permission='write' AND r.released_at IS NULL AND a.state='active'
ON CONFLICT DO NOTHING;
