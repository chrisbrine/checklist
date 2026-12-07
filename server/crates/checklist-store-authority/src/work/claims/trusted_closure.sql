SELECT details::jsonb
FROM checklist.workflow_records
WHERE project_id=$1 AND parent_id=$2 AND family='native_closure'
  AND actor='checklist-native-lifecycle'
  AND details->>'observation_ref'=$3
  AND details->'old_authorization_generation'=to_jsonb($4::bigint)
  AND details->>'installation'=$5 AND details->>'execution_domain'=$6
  AND details->>'evidence_basis'='process_and_registry'
  AND details->>'process_state' IN ('gone','replaced')
  AND details->>'registry_state' IN ('absent','replaced')
