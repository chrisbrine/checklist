INSERT INTO checklist.move_import (
    target_incarnation,source_incarnation,source_snapshot,source_fence,manifest_digest,target_build,
    bucket,source_fence_digest,source_capture_manifest,object_namespace,staging_budget,reserved_bytes,namespace_token
) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13)
