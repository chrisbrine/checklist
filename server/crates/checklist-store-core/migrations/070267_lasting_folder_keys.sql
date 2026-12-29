-- CL-1027: recognise a bound folder after a recreated container or a restart.
-- root_ref and root_fingerprint stay the binding's name, as its conversations attested it.
SET LOCAL search_path TO checklist, pg_catalog;

ALTER TABLE workspace_grants
    ADD COLUMN folder_key entity_id,
    ADD COLUMN folder_path entity_id,
    ADD CONSTRAINT workspace_grants_folder_check
        CHECK ((folder_key IS NULL) = (folder_path IS NULL));
