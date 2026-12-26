-- CL-744: Attach L3 Epic reference triggers to integration_links (masking
-- webhook_secret_ciphertext and high-churn cursor/summary columns, and never
-- attaching reference triggers to integration_connections) and propagate
-- least-privilege role grants for the six integration tables.
SET LOCAL search_path TO checklist, pg_catalog;

CREATE TRIGGER epic_ref_lock
    BEFORE INSERT OR UPDATE OR DELETE ON integration_links
    FOR EACH STATEMENT EXECUTE FUNCTION lock_epic_references();

CREATE TRIGGER epic_ref_row
    AFTER INSERT OR UPDATE OR DELETE ON integration_links
    FOR EACH ROW EXECUTE FUNCTION maintain_epic_reference_row(
        'record',
        'webhook_secret_ciphertext',
        'cursor_state',
        'last_run_summary',
        'last_error_code',
        'updated_at'
    );

DO $$
DECLARE grantee text;
BEGIN
    FOR grantee IN
        SELECT DISTINCT r.rolname
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        CROSS JOIN LATERAL aclexplode(c.relacl) a
        JOIN pg_roles r ON r.oid = a.grantee
        WHERE n.nspname = 'checklist' AND c.relname = 'projects'
          AND a.privilege_type = 'SELECT'
    LOOP
        EXECUTE format(
            'GRANT SELECT ON TABLE checklist.integration_connections, checklist.integration_links, checklist.external_items, checklist.integration_actions, checklist.integration_check_runs, checklist.integration_check_run_observers TO %I',
            grantee
        );
    END LOOP;

    FOR grantee IN
        SELECT DISTINCT r.rolname
        FROM pg_class c
        JOIN pg_namespace n ON n.oid = c.relnamespace
        CROSS JOIN LATERAL aclexplode(c.relacl) a
        JOIN pg_roles r ON r.oid = a.grantee
        WHERE n.nspname = 'checklist' AND c.relname = 'tickets'
          AND a.privilege_type = 'INSERT'
    LOOP
        EXECUTE format(
            'GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE checklist.integration_connections, checklist.integration_links, checklist.external_items, checklist.integration_actions, checklist.integration_check_runs, checklist.integration_check_run_observers TO %I',
            grantee
        );
    END LOOP;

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
            'GRANT SELECT, UPDATE ON TABLE checklist.integration_links, checklist.external_items, checklist.integration_check_runs TO %I',
            grantee
        );
        EXECUTE format(
            'GRANT SELECT, DELETE ON TABLE checklist.integration_actions TO %I',
            grantee
        );
    END LOOP;
END $$;
