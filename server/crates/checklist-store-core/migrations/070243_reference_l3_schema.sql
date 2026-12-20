-- CL-769 phase A: the empty compact L3 reference layout next to epic_incoming_refs
-- (docs/server/reference-index-layout-study.md section 6, step 1). L3 stores each target
-- string once (epic_ref_targets), each source once with a bigint ID (epic_ref_sources),
-- each source's JSON key set once per distinct set (epic_ref_shapes, epic_ref_shape_keys),
-- and one edge row per remaining string value (epic_ref_edges). The edge set of a source is
-- its shape's keys plus its edge rows; the two never overlap. epic_incoming_refs stays
-- authoritative: every reader keeps using it until a validated reader cutover.
-- Every table starts empty, so this migration takes milliseconds on any store size.
SET LOCAL search_path TO checklist, pg_catalog;

-- Lookups by string read the ID from the index alone (INCLUDE), without the heap.
CREATE TABLE epic_ref_targets (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    target entity_id NOT NULL,
    CONSTRAINT epic_ref_targets_target_key UNIQUE (target) INCLUDE (id)
);

-- A shape's keys in bytewise order; digest is the SHA-256 of their hex forms joined by ','.
CREATE TABLE epic_ref_shapes (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    digest sha256_digest NOT NULL UNIQUE,
    key_strings text[] COLLATE "C" NOT NULL CHECK (cardinality(key_strings) > 0)
);

CREATE TABLE epic_ref_shape_keys (
    shape bigint NOT NULL,
    target bigint NOT NULL,
    PRIMARY KEY (shape, target)
);
CREATE INDEX epic_ref_shape_keys_target_idx ON epic_ref_shape_keys (target, shape);

-- source_kind compares bytewise, like source_id and source_project_id (entity_id).
CREATE TABLE epic_ref_sources (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    source_kind text COLLATE "C" NOT NULL CHECK (source_kind IN ('record', 'event')),
    source_id entity_id NOT NULL,
    source_project_id entity_id REFERENCES projects,
    shape bigint,
    CONSTRAINT epic_ref_sources_source_key
        UNIQUE NULLS NOT DISTINCT (source_project_id, source_kind, source_id) INCLUDE (id, shape)
);
CREATE INDEX epic_ref_sources_shape_idx ON epic_ref_sources (shape);

CREATE TABLE epic_ref_edges (
    source bigint NOT NULL,
    target bigint NOT NULL,
    PRIMARY KEY (source, target)
);
CREATE INDEX epic_ref_edges_target_idx ON epic_ref_edges (target, source);

-- Rollout state, installation-local and written only by the operator's commands (no row
-- until the first one; no row means L3 is maintained). l3_writes lets an operator stop L3
-- maintenance at once without a deploy; L3 is then stale until epic_ref_l3_rebuild() and a
-- new backfill. The backfill and the validation record their completion here; a later
-- reader cutover requires both.
CREATE TABLE epic_ref_layout (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    l3_writes boolean NOT NULL DEFAULT true,
    backfill_started_at timestamptz,
    backfill_completed_at timestamptz,
    backfill_stop boolean NOT NULL DEFAULT false,
    validated_run bigint
);

-- Backfill progress, one row per walk in walk order, written by the backfill when it
-- starts: every table with the epic_ref_row trigger in primary-key order, then
-- epic_incoming_refs itself for the sources that no structural row produces (move-import
-- Epic proofs under raw record IDs).
CREATE TABLE epic_ref_backfill (
    source_table text COLLATE "C" PRIMARY KEY,
    ordinal integer NOT NULL UNIQUE,
    after_key text[],
    done boolean NOT NULL DEFAULT false,
    rows_read bigint NOT NULL DEFAULT 0,
    drift_sources bigint NOT NULL DEFAULT 0,
    carried_edges bigint NOT NULL DEFAULT 0,
    updated_at timestamptz
);

-- Validation runs compare every source's L0 and L3 edge sets (count and SHA-256 of the
-- hex-sorted targets, as move_verify REFERENCE_PROOFS does) in resumable chunks.
CREATE TABLE epic_ref_validation_runs (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    started_at timestamptz NOT NULL DEFAULT now(),
    finished_at timestamptz,
    backfill_completed_at timestamptz,
    walk text NOT NULL DEFAULT 'l0' CHECK (walk IN ('l0', 'l3', 'done')),
    after_key text[],
    sources_l0 bigint NOT NULL DEFAULT 0,
    edges_l0 bigint NOT NULL DEFAULT 0,
    sources_l3 bigint NOT NULL DEFAULT 0,
    differences bigint NOT NULL DEFAULT 0
);
CREATE TABLE epic_ref_validation_diffs (
    run bigint NOT NULL REFERENCES epic_ref_validation_runs,
    kind text NOT NULL CHECK (kind IN ('content', 'missing_l3', 'missing_l0', 'dangling', 'shape')),
    source_project_id text,
    source_kind text,
    source_id text,
    detail jsonb NOT NULL DEFAULT '{}'
);
CREATE INDEX epic_ref_validation_diffs_run_idx ON epic_ref_validation_diffs (run);
ALTER TABLE epic_ref_layout ADD FOREIGN KEY (validated_run) REFERENCES epic_ref_validation_runs;

-- Whoever writes epic_incoming_refs (through the trigger or the importer) also writes L3
-- and reads the l3_writes switch. Default privileges already cover the API role; this
-- mirrors explicit grants such as the recovery worker's onto the new tables.
DO $grants$
DECLARE
    grantee text;
BEGIN
    FOR grantee IN
        SELECT DISTINCT a.grantee::regrole::text
        FROM pg_class c CROSS JOIN LATERAL aclexplode(c.relacl) a
        WHERE c.oid = 'checklist.epic_incoming_refs'::regclass
          AND a.privilege_type IN ('INSERT', 'DELETE')
          AND a.grantee <> 0 AND a.grantee <> c.relowner
    LOOP
        EXECUTE format('GRANT SELECT, INSERT, UPDATE, DELETE ON checklist.epic_ref_targets,
            checklist.epic_ref_shapes, checklist.epic_ref_shape_keys, checklist.epic_ref_sources,
            checklist.epic_ref_edges TO %s', grantee);
        EXECUTE format('GRANT SELECT ON checklist.epic_ref_layout TO %s', grantee);
    END LOOP;
END
$grants$;
