INSERT INTO checklist.epic_unproven_sources (source_kind,source_id,source_project_id,reason)
VALUES ($1,$2,$3,$4)
ON CONFLICT (source_project_id,source_kind,source_id) DO UPDATE SET reason=EXCLUDED.reason
