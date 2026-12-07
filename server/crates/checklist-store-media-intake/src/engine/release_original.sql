SELECT h.object_id,h.details-'closed',g.source_scope
FROM checklist.storage_holds h
JOIN checklist.transfer_grants g ON g.hold_id=h.id AND g.object_id=h.object_id
WHERE h.project_id=$1 AND h.id=$2 AND h.kind='reader' AND h.owner_reference_id=$3
  AND h.details ? 'media_target_id'
  AND g.method='GET' AND g.issuer_id=$4 AND g.issuer_generation=$5 AND g.generation=$6
