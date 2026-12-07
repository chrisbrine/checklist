SELECT EXISTS (SELECT FROM checklist.commands WHERE principal=$1 AND receipt_kind='command'
   AND legacy_digest IS NOT NULL),
EXISTS (SELECT FROM checklist.commands WHERE principal=$1 AND receipt_kind='command'
   AND ($2::text IS NOT NULL AND project_id::text IS DISTINCT FROM $2))
