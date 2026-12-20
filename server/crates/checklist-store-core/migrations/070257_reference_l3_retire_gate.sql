-- CL-782 phase C, first step: the gate that epic_incoming_refs (L0) retirement must pass.
-- Retirement itself (stop writing L0, then drop it with its indexes) is a later migration
-- that calls epic_ref_l0_retirement_check() and requires a receipt recorded here; until
-- then L0 stays dual-written and setting readers back to 'l0' stays the instant rollback.
-- The gate refuses (55000) without recorded parity: readers on L3 for the whole soak, a
-- passing validation that finished while readers used L3 and is still the latest finished
-- run of the current backfill, and a verified complete backup generation taken after it.
SET LOCAL search_path TO checklist, pg_catalog;

-- One row per passed gate; written only by epic_ref_retire_l0().
CREATE TABLE epic_ref_retirement_receipts (
    id bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    recorded_at timestamptz NOT NULL DEFAULT now(),
    evidence jsonb NOT NULL
);

-- The recorded parity that allows L0 retirement now, or a 55000 refusal naming what is missing.
CREATE FUNCTION epic_ref_l0_retirement_check(soak interval DEFAULT interval '7 days') RETURNS jsonb
LANGUAGE plpgsql STABLE SET search_path = checklist, pg_catalog AS $$
DECLARE
    state record;
    run record;
    backup record;
    missing text;
BEGIN
    SELECT * INTO state FROM epic_ref_layout l WHERE l.singleton;
    SELECT * INTO run FROM epic_ref_validation_runs r WHERE r.finished_at IS NOT NULL ORDER BY r.id DESC LIMIT 1;
    SELECT b.id, b.completed_at INTO backup FROM backup_generations b
    WHERE b.state = 'complete' AND b.verified_at IS NOT NULL AND b.completed_at > run.finished_at
    ORDER BY b.completed_at, b.id LIMIT 1;
    missing := CASE
        WHEN soak IS NULL OR soak < interval '1 day' THEN 'the soak must be at least one day'
        WHEN state.readers IS DISTINCT FROM 'l3' OR NOT epic_ref_reads_l3() THEN 'readers do not use L3'
        WHEN state.readers_since IS NULL OR state.readers_since > now() - soak THEN 'readers have used L3 for less than the soak'
        WHEN state.backfill_completed_at IS NULL OR state.validated_run IS NULL
             OR run.id IS DISTINCT FROM state.validated_run OR run.differences IS DISTINCT FROM 0
             OR run.backfill_completed_at IS DISTINCT FROM state.backfill_completed_at
            THEN 'the latest finished validation run did not pass on the current backfill'
        WHEN run.started_at IS NULL OR run.started_at < state.readers_since THEN 'no passing validation started after readers moved to L3'
        WHEN backup.id IS NULL THEN 'no verified backup generation completed after that validation'
    END;
    IF missing IS NOT NULL THEN
        RAISE EXCEPTION USING ERRCODE = '55000', MESSAGE = 'L0 retirement refused: ' || missing;
    END IF;
    RETURN jsonb_build_object('readers_since', state.readers_since, 'soak', soak::text,
        'validated_run', run.id, 'validation_finished_at', run.finished_at,
        'backfill_completed_at', state.backfill_completed_at, 'edges_l0', run.edges_l0,
        'sources_l0', run.sources_l0, 'backup_generation', backup.id, 'backup_completed_at', backup.completed_at);
END
$$;

-- The operator's record that the gate passed; the retirement migration requires one.
CREATE FUNCTION epic_ref_retire_l0(soak interval DEFAULT interval '7 days') RETURNS bigint
LANGUAGE sql SET search_path = checklist, pg_catalog AS $$
    INSERT INTO epic_ref_retirement_receipts (evidence) VALUES (epic_ref_l0_retirement_check(soak)) RETURNING id
$$;

REVOKE EXECUTE ON FUNCTION epic_ref_retire_l0(interval) FROM PUBLIC;
REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON epic_ref_retirement_receipts FROM PUBLIC;
DO $grants$
DECLARE
    grantee text;
BEGIN
    FOR grantee IN
        SELECT DISTINCT a.grantee::regrole::text
        FROM pg_class c CROSS JOIN LATERAL aclexplode(c.relacl) a
        WHERE c.oid = 'checklist.epic_ref_retirement_receipts'::regclass
          AND a.privilege_type IN ('INSERT', 'UPDATE', 'DELETE', 'TRUNCATE')
          AND a.grantee <> 0 AND a.grantee <> c.relowner
    LOOP
        EXECUTE format('REVOKE INSERT, UPDATE, DELETE, TRUNCATE ON checklist.epic_ref_retirement_receipts FROM %s', grantee);
    END LOOP;
END
$grants$;
