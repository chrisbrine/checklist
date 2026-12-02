SET LOCAL search_path TO checklist, pg_catalog;

-- The earlier newest/daily confirmations remain history. They do not set this value.
ALTER TABLE installation
    ADD COLUMN backup_keep_count integer NOT NULL DEFAULT 2 CHECK (backup_keep_count >= 1);
