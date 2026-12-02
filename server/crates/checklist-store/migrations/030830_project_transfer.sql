SET LOCAL search_path TO checklist, pg_catalog;

-- A rolled-back namespace remains reserved. Legacy receipts without the
-- transfer namespace stay readable without being treated as replay proof.
CREATE UNIQUE INDEX project_import_source_namespace
    ON workflow_records(project_id, (details->>'source_namespace') COLLATE "C")
    WHERE family='import_receipt' AND details ? 'source_namespace';
