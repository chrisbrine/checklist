UPDATE checklist.object_references SET active=false
WHERE object_id=$1 AND project_id=$2 AND ref_kind=$3 AND ref_id=$4 AND representation=$5
