-- CL-845: Grant project_work_fences lock/install privileges (and idempotently
-- ensure retention/reference-trigger tables and sequences) to every role that
-- can update checklist.storage_jobs (notably the private recovery worker on
-- production installations, which failed retention_bytes rechecks with
-- SQLSTATE 42501 "permission denied for table project_work_fences").
DO $$
DECLARE grantee text;
BEGIN
    FOR grantee IN
        SELECT DISTINCT r.rolname
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        CROSS JOIN LATERAL aclexplode(c.relacl) a
        JOIN pg_roles r ON r.oid = a.grantee
        WHERE n.nspname = 'checklist' AND c.relname = 'storage_jobs'
          AND a.privilege_type = 'UPDATE'
    LOOP
        EXECUTE format(
            'GRANT INSERT, UPDATE (project_id) ON TABLE checklist.project_work_fences TO %I',
            grantee
        );
        EXECUTE format(
            'GRANT INSERT, DELETE ON TABLE checklist.epic_unproven_sources TO %I',
            grantee
        );
        EXECUTE format(
            'GRANT INSERT, UPDATE, DELETE ON TABLE checklist.epic_ref_targets, checklist.epic_ref_shapes, checklist.epic_ref_shape_keys, checklist.epic_ref_sources, checklist.epic_ref_edges, checklist.retention_record_proofs TO %I',
            grantee
        );
        EXECUTE format(
            'GRANT USAGE ON SEQUENCE checklist.epic_ref_targets_id_seq, checklist.epic_ref_shapes_id_seq, checklist.epic_ref_sources_id_seq TO %I',
            grantee
        );
    END LOOP;
END $$;
