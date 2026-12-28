-- CL-980: keep Off, the current interval, the 48-hour default and the revision.
SET LOCAL search_path TO checklist, pg_catalog;

ALTER TABLE installation
    DROP CONSTRAINT installation_integration_check_interval_hours_check,
    ALTER COLUMN integration_check_interval_hours TYPE numeric,
    ADD CONSTRAINT installation_integration_check_interval_hours_check
        CHECK (integration_check_interval_hours BETWEEN 0.1 AND 720);
