SELECT EXISTS (
   SELECT FROM checklist.legacy_principal_bindings b
   JOIN checklist.commands prior ON prior.principal=b.legacy_principal
   JOIN checklist.commands candidate ON candidate.principal=$2
      AND prior.command_id=candidate.command_id
      AND prior.project_id IS NOT DISTINCT FROM candidate.project_id
   WHERE b.source_snapshot_id=$1 AND b.verified_principal=$3
      AND prior.receipt_kind='command' AND candidate.receipt_kind='command'
      AND prior.legacy_digest IS NOT NULL AND candidate.legacy_digest IS NOT NULL
)
