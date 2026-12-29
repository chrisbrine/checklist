-- CL-1041: Durable per-provider public OAuth device-flow client IDs so owners
-- never have to re-enter GitHub or Sentry app Client IDs on reauthorization,
-- server restart, deploy, or disconnect.
SET LOCAL search_path TO checklist, pg_catalog;

CREATE TABLE integration_oauth_clients (
    provider_id text PRIMARY KEY CHECK (provider_id ~ '^[a-z0-9][a-z0-9_-]{0,63}$'),
    client_id text NOT NULL
        CHECK (octet_length(client_id) BETWEEN 8 AND 64 AND client_id ~ '^[A-Za-z0-9.-]+$'),
    updated_at timestamptz NOT NULL,
    updated_by text NOT NULL CHECK (octet_length(btrim(updated_by)) BETWEEN 1 AND 512)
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
            'GRANT SELECT ON TABLE checklist.integration_oauth_clients TO %I',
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
            'GRANT SELECT, INSERT, UPDATE, DELETE ON TABLE checklist.integration_oauth_clients TO %I',
            grantee
        );
    END LOOP;
END $$;
